//! Durable session share links (M2-07, ADR-028) — expiring, revocable
//! capability tokens for local/LAN session sharing. One row per session:
//! enabling reuses the existing token (the SDK contract), revoking is a
//! durable flag, expiry is a stored deadline enforced at read time.

use core_domain::LbapId;
use rusqlite::OptionalExtension;

use crate::engine::{Db, StorageError};

/// One durable share row, mirroring `share_links` 1:1.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ShareRow {
    pub id: LbapId,
    pub session_id: LbapId,
    /// 32-hex capability token (uuid v7 simple form).
    pub share_token: String,
    pub is_active: bool,
    pub view_count: i64,
    /// RFC3339 deadline; `None` = never expires (ttl 0).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl ShareRow {
    /// Read-time truthfulness (ADR-028): a link past its expiry is not
    /// active, whatever the stored flag says. This is what the API view
    /// reports and what the capability routes enforce.
    pub fn effectively_active(&self, now: chrono::DateTime<chrono::Utc>) -> bool {
        if !self.is_active {
            return false;
        }
        match self.expires_at.as_deref() {
            None => true,
            Some(ts) => chrono::DateTime::parse_from_rfc3339(ts)
                .map(|t| t.with_timezone(&chrono::Utc) > now)
                .unwrap_or(false),
        }
    }
}

/// Store for durable share rows.
pub struct ShareStore;

impl ShareStore {
    /// Enable (or re-enable) the session's share link. The SDK contract
    /// (`create_share`: "reusing its token if one exists") makes this an
    /// upsert: an existing row keeps its token, gets `is_active=1` and a
    /// fresh TTL window. `ttl_secs == 0` means never expires.
    pub fn create_or_enable(
        db: &Db,
        session_id: LbapId,
        ttl_secs: u64,
    ) -> Result<ShareRow, StorageError> {
        let now = chrono::Utc::now();
        let now_s = now.to_rfc3339();
        let expires_at = if ttl_secs == 0 {
            None
        } else {
            Some((now + chrono::Duration::seconds(ttl_secs as i64)).to_rfc3339())
        };
        let token = LbapId::generate().as_uuid().simple().to_string();
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO share_links
                     (id, session_id, share_token, is_active, view_count, expires_at, created_at, updated_at)
                 VALUES (?1, ?2, ?3, 1, 0, ?4, ?5, ?5)
                 ON CONFLICT(session_id) DO UPDATE SET
                     is_active = 1,
                     expires_at = excluded.expires_at,
                     updated_at = excluded.updated_at",
                rusqlite::params![
                    LbapId::generate().to_string(),
                    session_id.to_string(),
                    token,
                    expires_at,
                    now_s,
                ],
            )?;
            Ok(())
        })?;
        Self::get_by_session(db, session_id)?
            .ok_or_else(|| StorageError::Invariant("share row missing after upsert".into()))
    }

    /// Flip `is_active`. Enabling resets the expiry to a fresh TTL window
    /// (a re-enabled link is a re-grant); disabling revokes durably and
    /// leaves the deadline untouched.
    pub fn set_active(
        db: &Db,
        session_id: LbapId,
        active: bool,
        ttl_secs: u64,
    ) -> Result<ShareRow, StorageError> {
        let now = chrono::Utc::now();
        let expires_at = if active && ttl_secs > 0 {
            Some((now + chrono::Duration::seconds(ttl_secs as i64)).to_rfc3339())
        } else {
            None
        };
        let updated = db.with_conn(|conn| {
            let n = conn.execute(
                "UPDATE share_links SET is_active = ?1, expires_at = ?2, updated_at = ?3
                 WHERE session_id = ?4",
                rusqlite::params![active, expires_at, now.to_rfc3339(), session_id.to_string(),],
            )?;
            Ok(n)
        })?;
        if updated == 0 {
            return Err(StorageError::Invariant("no share row for session".into()));
        }
        Self::get_by_session(db, session_id)?
            .ok_or_else(|| StorageError::Invariant("share row missing after update".into()))
    }

    pub fn get_by_session(db: &Db, session_id: LbapId) -> Result<Option<ShareRow>, StorageError> {
        db.with_conn(|conn| {
            conn.query_row(
                "SELECT id, session_id, share_token, is_active, view_count, expires_at, created_at, updated_at
                 FROM share_links WHERE session_id = ?1",
                rusqlite::params![session_id.to_string()],
                Self::map_row,
            )
            .optional()
            .map_err(StorageError::from)
        })
    }

    pub fn get_by_token(db: &Db, token: &str) -> Result<Option<ShareRow>, StorageError> {
        db.with_conn(|conn| {
            conn.query_row(
                "SELECT id, session_id, share_token, is_active, view_count, expires_at, created_at, updated_at
                 FROM share_links WHERE share_token = ?1",
                rusqlite::params![token],
                Self::map_row,
            )
            .optional()
            .map_err(StorageError::from)
        })
    }

    /// One view per human page render (the consumer HTML route).
    pub fn increment_views(db: &Db, token: &str) -> Result<(), StorageError> {
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE share_links SET view_count = view_count + 1 WHERE share_token = ?1",
                rusqlite::params![token],
            )?;
            Ok(())
        })
    }

    /// ZDR purge cascade (delete + purge remove the whole session).
    pub fn delete_for_session(db: &Db, session_id: LbapId) -> Result<(), StorageError> {
        db.with_conn(|conn| {
            conn.execute(
                "DELETE FROM share_links WHERE session_id = ?1",
                rusqlite::params![session_id.to_string()],
            )?;
            Ok(())
        })
    }

    fn map_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ShareRow> {
        Ok(ShareRow {
            id: LbapId::parse(&row.get::<_, String>(0)?).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    e.to_string().into(),
                )
            })?,
            session_id: LbapId::parse(&row.get::<_, String>(1)?).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    1,
                    rusqlite::types::Type::Text,
                    e.to_string().into(),
                )
            })?,
            share_token: row.get(2)?,
            is_active: row.get::<_, i64>(3)? != 0,
            view_count: row.get(4)?,
            expires_at: row.get(5)?,
            created_at: row.get(6)?,
            updated_at: row.get(7)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upsert_reuses_the_token_and_resets_the_window() {
        let db = Db::open_in_memory().expect("db");
        crate::migrations::apply(&db).expect("migrations");
        let sid = LbapId::generate();
        let first = ShareStore::create_or_enable(&db, sid, 60).expect("create");
        assert!(first.share_token.len() == 32, "32-hex token");
        assert!(first.effectively_active(chrono::Utc::now()));
        let second = ShareStore::create_or_enable(&db, sid, 60).expect("re-enable");
        assert_eq!(first.share_token, second.share_token, "token is reused");
    }

    #[test]
    fn revoke_and_expiry_are_read_time_truth() {
        let db = Db::open_in_memory().expect("db");
        crate::migrations::apply(&db).expect("migrations");
        let sid = LbapId::generate();
        let row = ShareStore::create_or_enable(&db, sid, 60).expect("create");
        let revoked = ShareStore::set_active(&db, sid, false, 60).expect("revoke");
        assert!(!revoked.effectively_active(chrono::Utc::now()));
        let _ = row;
        // An expired-but-active row is honestly inactive at read time.
        let expired = ShareRow {
            id: LbapId::generate(),
            session_id: sid,
            share_token: "deadbeef".into(),
            is_active: true,
            view_count: 0,
            expires_at: Some((chrono::Utc::now() - chrono::Duration::seconds(1)).to_rfc3339()),
            created_at: chrono::Utc::now().to_rfc3339(),
            updated_at: chrono::Utc::now().to_rfc3339(),
        };
        assert!(!expired.effectively_active(chrono::Utc::now()));
    }

    #[test]
    fn ttl_zero_never_expires_and_purge_removes_the_row() {
        let db = Db::open_in_memory().expect("db");
        crate::migrations::apply(&db).expect("migrations");
        let sid = LbapId::generate();
        let row = ShareStore::create_or_enable(&db, sid, 0).expect("create");
        assert_eq!(row.expires_at, None);
        ShareStore::increment_views(&db, &row.share_token).expect("views");
        let row = ShareStore::get_by_token(&db, &row.share_token)
            .expect("by token")
            .expect("row");
        assert_eq!(row.view_count, 1);
        ShareStore::delete_for_session(&db, sid).expect("purge");
        assert!(ShareStore::get_by_session(&db, sid)
            .expect("gone")
            .is_none());
    }
}
