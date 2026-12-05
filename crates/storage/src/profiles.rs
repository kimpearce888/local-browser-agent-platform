//! Profile registry rows (PSD §3.3, M1-08): one `profiles` row per
//! persistent Chromium profile, one `profile_sessions` row per
//! profile→session use. The rows are the registry of record; the
//! snapshot/working-copy files live under the profile FS store owned by
//! browser-runtime's `ProfileManager` (directories are NEVER exposed to
//! the Python worker — PSD §4).

use core_domain::LbapId;
use rusqlite::{Connection, OptionalExtension};

use crate::engine::{Db, StorageError};

/// Which Chromium the profile runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChromeKind {
    /// The pinned, SHA-256-verified Chromium-for-Testing download.
    ManagedChromium,
    /// The operator's own Chrome copy — outside LBAP's control; every
    /// surface that shows this profile must carry the explicit warning.
    LocalChrome,
}

impl ChromeKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::ManagedChromium => "managed_chromium",
            Self::LocalChrome => "local_chrome",
        }
    }

    fn from_str(raw: &str) -> Option<Self> {
        match raw {
            "managed_chromium" => Some(Self::ManagedChromium),
            "local_chrome" => Some(Self::LocalChrome),
            _ => None,
        }
    }
}

/// The explicit warning carried by every local-Chrome profile surface
/// (M1-08 requirement: "explicit local Chrome copy warning").
pub const LOCAL_CHROME_WARNING: &str = "This profile runs on your local Chrome copy, not the managed Chromium-for-Testing build: its update cadence, flags and telemetry are outside LBAP's control.";

/// One profile row, mirroring the `profiles` table 1:1.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ProfileRow {
    pub id: LbapId,
    pub name: String,
    pub current_version: i64,
    pub chrome_kind: ChromeKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// One profile→session linkage row, mirroring `profile_sessions` 1:1.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ProfileSessionRow {
    pub profile_id: LbapId,
    pub session_id: LbapId,
    pub snapshot_version: i64,
    pub used_at: String,
}

fn row_from(conn: &Connection, id: &str) -> rusqlite::Result<Option<ProfileRow>> {
    conn.query_row(
        "SELECT id, name, current_version, chrome_kind, last_used_at, created_at, updated_at
         FROM profiles WHERE id = ?1",
        [id],
        |r| {
            let kind_raw: String = r.get(3)?;
            Ok(ProfileRow {
                id: LbapId::parse(&r.get::<_, String>(0)?)
                    .expect("stored profile ids are canonical uuids"),
                name: r.get(1)?,
                current_version: r.get(2)?,
                chrome_kind: ChromeKind::from_str(&kind_raw)
                    .expect("chrome_kind values are only ever written from the enum"),
                last_used_at: r.get(4)?,
                created_at: r.get(5)?,
                updated_at: r.get(6)?,
            })
        },
    )
    .optional()
}

fn link_from(
    conn: &Connection,
    profile_id: &str,
    session_id: &str,
) -> rusqlite::Result<Option<ProfileSessionRow>> {
    conn.query_row(
        "SELECT profile_id, session_id, snapshot_version, used_at
         FROM profile_sessions WHERE profile_id = ?1 AND session_id = ?2",
        [profile_id, session_id],
        |r| {
            Ok(ProfileSessionRow {
                profile_id: LbapId::parse(&r.get::<_, String>(0)?)
                    .expect("stored profile ids are canonical uuids"),
                session_id: LbapId::parse(&r.get::<_, String>(1)?)
                    .expect("stored session ids are canonical uuids"),
                snapshot_version: r.get(2)?,
                used_at: r.get(3)?,
            })
        },
    )
    .optional()
}

/// Store for profile registry rows.
pub struct ProfileStore;

impl ProfileStore {
    /// Create a profile row and return it.
    ///
    /// # Errors
    /// Fails when `chrome_kind` is invalid (callers pass the enum, so in
    /// practice only an sqlite failure surfaces).
    pub fn create(
        db: &Db,
        name: &str,
        chrome_kind: ChromeKind,
    ) -> Result<ProfileRow, StorageError> {
        let id = LbapId::generate();
        let now = chrono::Utc::now().to_rfc3339();
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO profiles (id, name, current_version, chrome_kind, created_at, updated_at)
                 VALUES (?1, ?2, 0, ?3, ?4, ?4)",
                rusqlite::params![id.to_string(), name, chrome_kind.as_str(), now],
            )?;
            Ok(())
        })?;
        Self::get(db, id)?.ok_or(StorageError::Invariant(
            "profile INSERT succeeded but the row is unreadable — corrupt index".to_string(),
        ))
    }

    /// Create a profile row with a CALLER-SUPPLIED id — the supervisor
    /// derives `user_data_dir` from the profile id before any row exists
    /// (M1-11 gate caught the missing seam; see ADR-021). Idempotent per
    /// id: an existing row wins (same id = same profile).
    pub fn create_with_id(
        db: &Db,
        id: LbapId,
        name: &str,
        chrome_kind: ChromeKind,
    ) -> Result<ProfileRow, StorageError> {
        let now = chrono::Utc::now().to_rfc3339();
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO profiles (id, name, current_version, chrome_kind, created_at, updated_at)
                 VALUES (?1, ?2, 0, ?3, ?4, ?4)
                 ON CONFLICT(id) DO NOTHING",
                rusqlite::params![id.to_string(), name, chrome_kind.as_str(), now],
            )?;
            Ok(())
        })?;
        Self::get(db, id)?.ok_or(StorageError::Invariant(
            "profile INSERT succeeded but the row is unreadable — corrupt index".to_string(),
        ))
    }

    /// Fetch one profile row.
    pub fn get(db: &Db, profile_id: LbapId) -> Result<Option<ProfileRow>, StorageError> {
        let id = profile_id.to_string();
        db.with_conn(|conn| row_from(conn, &id).map_err(Into::into))
    }

    /// All profile rows, newest first.
    pub fn list(db: &Db) -> Result<Vec<ProfileRow>, StorageError> {
        db.with_conn(|conn| {
            let mut stmt =
                conn.prepare("SELECT id FROM profiles ORDER BY created_at DESC, id DESC")?;
            let ids: Vec<String> = stmt
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            ids.into_iter()
                .map(|id| {
                    row_from(conn, &id)?.ok_or(StorageError::Invariant(format!(
                        "listed profile {id} vanished mid-iteration"
                    )))
                })
                .collect()
        })
    }

    /// Delete a profile row (the FS store is purged by the manager).
    ///
    /// # Errors
    /// `ProfileInUse` variant is not produced here; live working copies
    /// are enforced by the manager. Only sqlite failures surface.
    pub fn delete(db: &Db, profile_id: LbapId) -> Result<(), StorageError> {
        let id = profile_id.to_string();
        db.with_conn(|conn| {
            conn.execute("DELETE FROM profile_sessions WHERE profile_id = ?1", [&id])?;
            conn.execute("DELETE FROM profiles WHERE id = ?1", [&id])?;
            Ok(())
        })
    }

    /// CAS advance: set `current_version = next` only when the row is
    /// still at `expected`. Returns the updated row.
    ///
    /// # Errors
    /// `StorageError::Invariant` with `cas conflict` wording when another
    /// writer already advanced the version (caller decides to retry or
    /// surface the conflict — M1-08 "conflict-safe CAS commit").
    pub fn commit_version(
        db: &Db,
        profile_id: LbapId,
        expected: i64,
        next: i64,
    ) -> Result<ProfileRow, StorageError> {
        let id = profile_id.to_string();
        let now = chrono::Utc::now().to_rfc3339();
        let changed = db.with_conn(|conn| {
            conn.execute(
                "UPDATE profiles SET current_version = ?2, updated_at = ?3
                 WHERE id = ?1 AND current_version = ?4",
                rusqlite::params![id, next, now, expected],
            )?;
            Ok(conn.changes() == 1)
        })?;
        if !changed {
            return Err(StorageError::Invariant(format!(
                "cas conflict: profile {id} is not at version {expected} (another commit won)"
            )));
        }
        Self::get(db, profile_id)?.ok_or(StorageError::Invariant(
            "CAS UPDATE succeeded but the row is unreadable — corrupt index".to_string(),
        ))
    }

    /// Stamp `last_used_at` (clone-on-use bookkeeping).
    /// Rename a profile (v4 `PATCH /profiles/{id}` name field).
    pub fn rename(db: &Db, profile_id: LbapId, name: &str) -> Result<ProfileRow, StorageError> {
        if name.trim().is_empty() {
            return Err(StorageError::Invariant(
                "profile name must not be empty".to_string(),
            ));
        }
        Self::get(db, profile_id)?
            .ok_or_else(|| StorageError::Invariant(format!("profile {profile_id} not found")))?;
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE profiles SET name = ?2, updated_at = ?3 WHERE id = ?1",
                rusqlite::params![
                    profile_id.to_string(),
                    name.trim(),
                    chrono::Utc::now().to_rfc3339()
                ],
            )?;
            Ok(())
        })?;
        Ok(Self::get(db, profile_id)?.expect("row just updated"))
    }

    pub fn touch(db: &Db, profile_id: LbapId) -> Result<(), StorageError> {
        let id = profile_id.to_string();
        let now = chrono::Utc::now().to_rfc3339();
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE profiles SET last_used_at = ?2 WHERE id = ?1",
                rusqlite::params![id, now],
            )?;
            Ok(())
        })
    }

    /// Record (or refresh) the profile→session linkage for one clone-on-use.
    /// Unique on `(profile_id, session_id)`; re-linking updates the version
    /// and timestamp instead of duplicating the row.
    pub fn link_session(
        db: &Db,
        profile_id: LbapId,
        session_id: LbapId,
        snapshot_version: i64,
    ) -> Result<ProfileSessionRow, StorageError> {
        let profile = profile_id.to_string();
        let session = session_id.to_string();
        let now = chrono::Utc::now().to_rfc3339();
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO profile_sessions (profile_id, session_id, snapshot_version, used_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (profile_id, session_id)
                 DO UPDATE SET snapshot_version = excluded.snapshot_version,
                               used_at = excluded.used_at",
                rusqlite::params![profile, session, snapshot_version, now],
            )?;
            Ok(())
        })?;
        let row = db.with_conn(|conn| link_from(conn, &profile, &session).map_err(Into::into))?;
        row.ok_or(StorageError::Invariant(
            "profile_sessions UPSERT succeeded but the row is unreadable".to_string(),
        ))
    }

    /// The live linkage for one session, if any.
    pub fn session_link(
        db: &Db,
        profile_id: LbapId,
        session_id: LbapId,
    ) -> Result<Option<ProfileSessionRow>, StorageError> {
        let profile = profile_id.to_string();
        let session = session_id.to_string();
        db.with_conn(|conn| link_from(conn, &profile, &session).map_err(Into::into))
    }

    /// All sessions linked to a profile (delete-time safety checks).
    /// Distinct sessions with their profile links (M1-10 read model for
    /// the Sessions view): one row per (profile, session) pair, newest
    /// session usage first. Empty table → empty vec.
    pub fn sessions(db: &Db) -> Result<Vec<ProfileSessionRow>, StorageError> {
        db.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT profile_id, session_id FROM profile_sessions \
                 ORDER BY used_at DESC",
            )?;
            let pairs: Vec<(String, String)> = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            pairs
                .into_iter()
                .map(|(profile, session)| {
                    link_from(conn, &profile, &session)?.ok_or(StorageError::Invariant(
                        "listed link vanished mid-iteration".to_string(),
                    ))
                })
                .collect()
        })
    }

    pub fn links_for_profile(
        db: &Db,
        profile_id: LbapId,
    ) -> Result<Vec<ProfileSessionRow>, StorageError> {
        let profile = profile_id.to_string();
        db.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT session_id FROM profile_sessions WHERE profile_id = ?1 ORDER BY used_at",
            )?;
            let sessions: Vec<String> = stmt
                .query_map([&profile], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            sessions
                .into_iter()
                .map(|session| {
                    link_from(conn, &profile, &session)?.ok_or(StorageError::Invariant(
                        "listed link vanished mid-iteration".to_string(),
                    ))
                })
                .collect()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Db {
        let db = Db::open_in_memory().expect("db");
        crate::migrations::apply(&db).expect("migrations");
        db
    }

    #[test]
    fn create_get_list_roundtrip() {
        let db = db();
        let a = ProfileStore::create(&db, "shopping", ChromeKind::ManagedChromium).expect("create");
        let _local = ProfileStore::create(&db, "work", ChromeKind::LocalChrome).expect("create");
        let got = ProfileStore::get(&db, a.id).expect("get").expect("row");
        assert_eq!(got.name, "shopping");
        assert_eq!(got.current_version, 0);
        assert_eq!(got.chrome_kind, ChromeKind::ManagedChromium);
        assert_eq!(got.created_at, got.updated_at);
        let rows = ProfileStore::list(&db).expect("list");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name, "work", "newest first");
        assert_eq!(rows[1].id, a.id);
    }

    #[test]
    fn cas_commit_advances_and_detects_conflicts() {
        let db = db();
        let p = ProfileStore::create(&db, "cas", ChromeKind::ManagedChromium).expect("create");
        // Conflict: expected 0 but another writer already moved to 1.
        ProfileStore::commit_version(&db, p.id, 0, 1).expect("first commit");
        let conflict = ProfileStore::commit_version(&db, p.id, 0, 2)
            .expect_err("stale expectation must conflict");
        assert!(conflict.to_string().contains("cas conflict"), "{conflict}");
        let next = ProfileStore::commit_version(&db, p.id, 1, 2).expect("second commit");
        assert_eq!(next.current_version, 2);
    }

    #[test]
    fn sessions_lists_distinct_pairs_newest_first() {
        let db = db();
        let p1 = ProfileStore::create(&db, "one", ChromeKind::ManagedChromium).expect("create");
        let p2 = ProfileStore::create(&db, "two", ChromeKind::ManagedChromium).expect("create");
        let s1 = LbapId::generate();
        let s2 = LbapId::generate();
        ProfileStore::link_session(&db, p1.id, s1, 1).expect("link 1");
        ProfileStore::link_session(&db, p2.id, s2, 1).expect("link 2");
        ProfileStore::link_session(&db, p1.id, s2, 2).expect("re-link across");
        let sessions = ProfileStore::sessions(&db).expect("sessions");
        assert_eq!(sessions.len(), 3, "one row per (profile, session) pair");
        assert_eq!(
            sessions.iter().map(|r| r.session_id).collect::<Vec<_>>()[..2],
            [s2, s2],
            "session s2 (touched last) first"
        );
        let empty =
            ProfileStore::sessions(&Db::open_in_memory().expect("db")).expect("sessions empty");
        assert!(empty.is_empty());
    }

    #[test]
    fn link_session_upserts_one_row_per_pair() {
        let db = db();
        let p = ProfileStore::create(&db, "linked", ChromeKind::ManagedChromium).expect("create");
        let s = LbapId::generate();
        let first = ProfileStore::link_session(&db, p.id, s, 3).expect("link");
        assert_eq!(first.snapshot_version, 3);
        ProfileStore::touch(&db, p.id).expect("touch");
        let again = ProfileStore::link_session(&db, p.id, s, 5).expect("re-link");
        assert_eq!(again.snapshot_version, 5, "refreshed, not duplicated");
        assert!(
            again.used_at >= first.used_at,
            "used_at monotonic on re-link"
        );
        let links = ProfileStore::links_for_profile(&db, p.id).expect("links");
        assert_eq!(links.len(), 1);
        assert_eq!(
            ProfileStore::session_link(&db, p.id, s)
                .expect("one")
                .map(|r| r.snapshot_version),
            Some(5)
        );
        assert!(ProfileStore::session_link(&db, p.id, LbapId::generate())
            .expect("none")
            .is_none());
    }

    #[test]
    fn delete_removes_rows_and_links() {
        let db = db();
        let p = ProfileStore::create(&db, "doomed", ChromeKind::ManagedChromium).expect("create");
        ProfileStore::link_session(&db, p.id, LbapId::generate(), 1).expect("link");
        ProfileStore::delete(&db, p.id).expect("delete");
        assert!(ProfileStore::get(&db, p.id).expect("get").is_none());
        assert!(ProfileStore::links_for_profile(&db, p.id)
            .expect("links")
            .is_empty());
    }

    #[test]
    fn migration_3_creates_profile_tables() {
        let db = db();
        let n: i64 = db
            .with_conn(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM schema_migrations WHERE version = 3",
                    [],
                    |r| r.get(0),
                )?)
            })
            .expect("count");
        assert_eq!(n, 1);
    }
}
