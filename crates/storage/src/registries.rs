//! Network policy registry (M2-02, ADR-023) — durable CRUD for the Cloud
//! V4 `/network-policies` surface: domain allow/block lists with a default
//! action and a version counter that bumps on every update.

use core_domain::LbapId;
use rusqlite::OptionalExtension;

use crate::engine::{Db, StorageError};

/// One network policy, mirroring the `network_policies` table 1:1.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct NetworkPolicyRow {
    pub id: LbapId,
    pub name: String,
    /// `allow` | `block` (v4 `NetworkPolicyView.defaultAction`).
    pub default_action: String,
    pub allow: Vec<String>,
    pub block: Vec<String>,
    /// Bumped by every successful update.
    pub version: i64,
    pub created_at: String,
    pub updated_at: String,
}

/// Registry for network policies.
pub struct NetworkPolicyStore;

impl NetworkPolicyStore {
    /// Validate and normalize a domain list: trim, lowercase, reject
    /// empties (v4 lists bare hostnames).
    fn normalize_domains(domains: &[String]) -> Result<Vec<String>, StorageError> {
        let mut out = Vec::new();
        for d in domains {
            let d = d.trim().to_ascii_lowercase();
            if d.is_empty() {
                return Err(StorageError::Invariant(
                    "policy domain entries must not be empty".to_string(),
                ));
            }
            if !out.contains(&d) {
                out.push(d);
            }
        }
        Ok(out)
    }

    /// Create a policy (version 1).
    pub fn create(
        db: &Db,
        name: &str,
        default_action: &str,
        allow: &[String],
        block: &[String],
    ) -> Result<NetworkPolicyRow, StorageError> {
        if name.trim().is_empty() {
            return Err(StorageError::Invariant(
                "policy name must not be empty".to_string(),
            ));
        }
        if default_action != "allow" && default_action != "block" {
            return Err(StorageError::Invariant(format!(
                "default_action must be allow|block, got {default_action:?}"
            )));
        }
        let id = LbapId::generate();
        let now = chrono::Utc::now().to_rfc3339();
        let allow = Self::normalize_domains(allow)?;
        let block = Self::normalize_domains(block)?;
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO network_policies
                     (id, name, default_action, allow, block, version, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?6)",
                rusqlite::params![
                    id.to_string(),
                    name.trim(),
                    default_action,
                    serde_json::json!(allow).to_string(),
                    serde_json::json!(block).to_string(),
                    now
                ],
            )?;
            Ok(())
        })?;
        Ok(Self::get(db, id)?.expect("row just inserted"))
    }

    /// Fetch one policy.
    pub fn get(db: &Db, policy_id: LbapId) -> Result<Option<NetworkPolicyRow>, StorageError> {
        let id = policy_id.to_string();
        db.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT * FROM network_policies WHERE id = ?1",
                    [&id],
                    row_to_policy,
                )
                .optional()?)
        })
    }

    /// List policies, newest first.
    pub fn list(db: &Db) -> Result<Vec<NetworkPolicyRow>, StorageError> {
        db.with_conn(|conn| {
            let mut stmt =
                conn.prepare("SELECT * FROM network_policies ORDER BY created_at DESC, id DESC")?;
            let rows = stmt
                .query_map([], row_to_policy)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    /// Update name/action/lists; bumps `version`. Partial: `None` fields
    /// stay.
    pub fn update(
        db: &Db,
        policy_id: LbapId,
        name: Option<&str>,
        default_action: Option<&str>,
        allow: Option<&[String]>,
        block: Option<&[String]>,
    ) -> Result<NetworkPolicyRow, StorageError> {
        Self::get(db, policy_id)?
            .ok_or_else(|| StorageError::Invariant(format!("policy {policy_id} not found")))?;
        if let Some(a) = default_action {
            if a != "allow" && a != "block" {
                return Err(StorageError::Invariant(format!(
                    "default_action must be allow|block, got {a:?}"
                )));
            }
        }
        let now = chrono::Utc::now().to_rfc3339();
        let allow_json = allow
            .map(Self::normalize_domains)
            .transpose()?
            .map(|l| serde_json::json!(l).to_string());
        let block_json = block
            .map(Self::normalize_domains)
            .transpose()?
            .map(|l| serde_json::json!(l).to_string());
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE network_policies SET
                     name = COALESCE(?2, name),
                     default_action = COALESCE(?3, default_action),
                     allow = COALESCE(?4, allow),
                     block = COALESCE(?5, block),
                     version = version + 1,
                     updated_at = ?6
                 WHERE id = ?1",
                rusqlite::params![
                    policy_id.to_string(),
                    name.map(str::trim),
                    default_action,
                    allow_json,
                    block_json,
                    now
                ],
            )?;
            Ok(())
        })?;
        Ok(Self::get(db, policy_id)?.expect("row just updated"))
    }

    /// Delete a policy; true when a row was removed.
    pub fn delete(db: &Db, policy_id: LbapId) -> Result<bool, StorageError> {
        let id = policy_id.to_string();
        db.with_conn(|conn| {
            conn.execute("DELETE FROM network_policies WHERE id = ?1", [&id])?;
            Ok(conn.changes() == 1)
        })
    }
}

fn row_to_policy(row: &rusqlite::Row<'_>) -> Result<NetworkPolicyRow, rusqlite::Error> {
    let parse_list = |col: &str| -> Result<Vec<String>, rusqlite::Error> {
        let raw: Option<String> = row.get(col)?;
        Ok(raw
            .and_then(|r| serde_json::from_str::<Vec<String>>(&r).ok())
            .unwrap_or_default())
    };
    Ok(NetworkPolicyRow {
        id: LbapId::parse(&row.get::<_, String>("id")?)
            .expect("stored policy ids are canonical uuids"),
        name: row.get("name")?,
        default_action: row.get("default_action")?,
        allow: parse_list("allow")?,
        block: parse_list("block")?,
        version: row.get("version")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

/// Local extension registry (M2-02, ADR-023): uploaded MV3 zips are stored
/// under the data root, SHA-256 pinned, and listed via `/extensions`.
/// Permission review and per-profile enable/disable are M2-05's scope —
/// `enabled` stays false until that machinery exists (honest default).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ExtensionRow {
    pub id: LbapId,
    pub name: String,
    pub version: String,
    /// Hex-encoded SHA-256 of the uploaded zip ("SHA-256 pin", TODO M2-05).
    pub sha256: String,
    /// Absolute path of the stored zip under the data root.
    pub path: String,
    pub size: i64,
    /// False until M2-05 adds the permission review flow.
    pub enabled: bool,
    pub created_at: String,
}

/// Registry for uploaded extensions.
pub struct ExtensionStore;

impl ExtensionStore {
    /// Register with a CALLER-SUPPLIED id — the API layer derives the zip
    /// path from the id before the bytes are written (ADR-021 seam).
    pub fn register_with_id(
        db: &Db,
        id: LbapId,
        name: &str,
        version: &str,
        sha256: &str,
        path: &str,
        size: i64,
    ) -> Result<ExtensionRow, StorageError> {
        Self::validate_and_insert(db, id, name, version, sha256, path, size)?;
        Ok(Self::get(db, id)?.expect("row just inserted"))
    }

    /// Register a stored zip (bytes already on disk, hash already computed
    /// by the API layer while writing).
    pub fn register(
        db: &Db,
        name: &str,
        version: &str,
        sha256: &str,
        path: &str,
        size: i64,
    ) -> Result<ExtensionRow, StorageError> {
        let id = LbapId::generate();
        Self::validate_and_insert(db, id, name, version, sha256, path, size)?;
        Ok(Self::get(db, id)?.expect("row just inserted"))
    }

    fn validate_and_insert(
        db: &Db,
        id: LbapId,
        name: &str,
        version: &str,
        sha256: &str,
        path: &str,
        size: i64,
    ) -> Result<(), StorageError> {
        if name.trim().is_empty() || version.trim().is_empty() {
            return Err(StorageError::Invariant(
                "extension name and version must not be empty".to_string(),
            ));
        }
        if sha256.len() != 64 || !sha256.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(StorageError::Invariant(
                "extension sha256 must be a 64-char hex digest".to_string(),
            ));
        }
        if size < 0 {
            return Err(StorageError::Invariant(
                "extension size must be non-negative".to_string(),
            ));
        }
        let now = chrono::Utc::now().to_rfc3339();
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO extensions (id, name, version, sha256, path, size, enabled, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7)",
                rusqlite::params![
                    id.to_string(),
                    name.trim(),
                    version.trim(),
                    sha256.to_ascii_lowercase(),
                    path,
                    size,
                    now
                ],
            )?;
            Ok(())
        })
    }

    /// Fetch one extension.
    pub fn get(db: &Db, extension_id: LbapId) -> Result<Option<ExtensionRow>, StorageError> {
        let id = extension_id.to_string();
        db.with_conn(|conn| {
            Ok(conn
                .query_row("SELECT * FROM extensions WHERE id = ?1", [&id], row_to_ext)
                .optional()?)
        })
    }

    /// List extensions, newest first.
    pub fn list(db: &Db) -> Result<Vec<ExtensionRow>, StorageError> {
        db.with_conn(|conn| {
            let mut stmt =
                conn.prepare("SELECT * FROM extensions ORDER BY created_at DESC, id DESC")?;
            let rows = stmt
                .query_map([], row_to_ext)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    /// Delete the registration row (the zip on disk is removed by the API
    /// layer, which owns the path).
    /// M7-05: the permission-review verdict — enable or disable an
    /// extension. Only ENABLED extensions get unpacked + loaded.
    pub fn set_enabled(
        db: &Db,
        extension_id: LbapId,
        enabled: bool,
    ) -> Result<Option<ExtensionRow>, StorageError> {
        let id = extension_id.to_string();
        let changed = db.with_conn(|conn| {
            conn.execute(
                "UPDATE extensions SET enabled = ?2 WHERE id = ?1",
                rusqlite::params![id, i64::from(enabled)],
            )?;
            Ok(conn.changes() > 0)
        })?;
        Ok(if changed {
            Self::get(db, extension_id)?
        } else {
            None
        })
    }

    pub fn delete(db: &Db, extension_id: LbapId) -> Result<Option<String>, StorageError> {
        let id = extension_id.to_string();
        db.with_conn(|conn| {
            let path: Option<String> = conn
                .query_row("SELECT path FROM extensions WHERE id = ?1", [&id], |r| {
                    r.get(0)
                })
                .optional()?;
            conn.execute("DELETE FROM extensions WHERE id = ?1", [&id])?;
            Ok(path)
        })
    }
}

fn row_to_ext(row: &rusqlite::Row<'_>) -> Result<ExtensionRow, rusqlite::Error> {
    Ok(ExtensionRow {
        id: LbapId::parse(&row.get::<_, String>("id")?)
            .expect("stored extension ids are canonical uuids"),
        name: row.get("name")?,
        version: row.get("version")?,
        sha256: row.get("sha256")?,
        path: row.get("path")?,
        size: row.get("size")?,
        enabled: row.get::<_, i64>("enabled")? != 0,
        created_at: row.get("created_at")?,
    })
}

/// One feedback submission (local `/feedback` sink, ADR-023): durable,
/// tied to a run/session when provided.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FeedbackRow {
    pub id: LbapId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<LbapId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<LbapId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rating: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<serde_json::Value>,
    pub created_at: String,
}

/// Store for the feedback sink.
pub struct FeedbackStore;

impl FeedbackStore {
    /// Persist one feedback submission (at least one of rating/comment/
    /// payload must be present).
    pub fn create(
        db: &Db,
        run_id: Option<LbapId>,
        session_id: Option<LbapId>,
        rating: Option<&str>,
        comment: Option<&str>,
        payload: Option<&serde_json::Value>,
    ) -> Result<FeedbackRow, StorageError> {
        if rating.is_none() && comment.is_none() && payload.is_none() {
            return Err(StorageError::Invariant(
                "feedback must include at least one of rating, comment or payload".to_string(),
            ));
        }
        let id = LbapId::generate();
        let now = chrono::Utc::now().to_rfc3339();
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO feedback (id, run_id, session_id, rating, comment, payload, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![
                    id.to_string(),
                    run_id.map(|r| r.to_string()),
                    session_id.map(|s| s.to_string()),
                    rating,
                    comment,
                    payload.map(|p| p.to_string()),
                    now
                ],
            )?;
            Ok(())
        })?;
        let stored = db.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT * FROM feedback WHERE id = ?1",
                    [id.to_string()],
                    row_to_feedback,
                )
                .optional()?)
        })?;
        stored.ok_or(StorageError::Invariant(
            "feedback INSERT succeeded but the row is unreadable".to_string(),
        ))
    }

    /// Count submissions (used by the diagnostics view).
    pub fn count(db: &Db) -> Result<i64, StorageError> {
        db.with_conn(|conn| {
            conn.query_row("SELECT COUNT(*) FROM feedback", [], |r| r.get::<_, i64>(0))
                .map_err(StorageError::from)
        })
    }
}

fn row_to_feedback(row: &rusqlite::Row<'_>) -> Result<FeedbackRow, rusqlite::Error> {
    Ok(FeedbackRow {
        id: LbapId::parse(&row.get::<_, String>("id")?)
            .expect("stored feedback ids are canonical uuids"),
        run_id: row
            .get::<_, Option<String>>("run_id")?
            .and_then(|s| LbapId::parse(&s).ok()),
        session_id: row
            .get::<_, Option<String>>("session_id")?
            .and_then(|s| LbapId::parse(&s).ok()),
        rating: row.get("rating")?,
        comment: row.get("comment")?,
        payload: row
            .get::<_, Option<String>>("payload")?
            .and_then(|raw| serde_json::from_str(&raw).ok()),
        created_at: row.get("created_at")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Db {
        Db::open_in_memory().expect("in-memory db")
    }

    #[test]
    fn policy_crud_with_version_bump_and_normalization() {
        let db = db();
        let p = NetworkPolicyStore::create(
            &db,
            "strict",
            "block",
            &["Example.COM".into(), "  example.com  ".into()],
            &[],
        )
        .expect("create");
        assert_eq!(p.allow, vec!["example.com"], "normalized + deduped");
        assert_eq!(p.version, 1);

        let u = NetworkPolicyStore::update(
            &db,
            p.id,
            Some("stricter"),
            None,
            None,
            Some(&["evil.io".into()]),
        )
        .expect("update");
        assert_eq!((u.name.as_str(), u.version), ("stricter", 2));
        assert_eq!(u.block, vec!["evil.io"]);
        assert_eq!(u.allow, vec!["example.com"], "untouched field stays");

        assert!(NetworkPolicyStore::create(&db, "x", "deny", &[], &[]).is_err());
        assert!(NetworkPolicyStore::create(&db, "", "allow", &[], &[]).is_err());
        assert!(NetworkPolicyStore::create(&db, "y", "allow", &["".into()], &[]).is_err());

        assert!(NetworkPolicyStore::delete(&db, p.id).expect("delete"));
        assert!(NetworkPolicyStore::get(&db, p.id).expect("get").is_none());
    }

    #[test]
    fn extension_registration_pins_sha256() {
        let db = db();
        let ext = ExtensionStore::register(
            &db,
            "adblock",
            "1.2.3",
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            "/data/extensions/x.zip",
            4096,
        )
        .expect("register");
        assert!(!ext.enabled, "M2-05 owns the review flow; default is off");
        assert_eq!(ext.sha256.len(), 64);
        assert!(ExtensionStore::register(&db, "bad", "1", "nothex", "/p", 1).is_err());
        assert!(ExtensionStore::register(&db, "", "1", &"A".repeat(64), "/p", 1).is_err());

        let listed = ExtensionStore::list(&db).expect("list");
        assert_eq!(listed.len(), 1);
        let removed = ExtensionStore::delete(&db, ext.id).expect("delete");
        assert_eq!(removed.as_deref(), Some("/data/extensions/x.zip"));
    }

    #[test]
    fn feedback_requires_content_and_persists() {
        let db = db();
        assert!(FeedbackStore::create(&db, None, None, None, None, None).is_err());
        let f = FeedbackStore::create(
            &db,
            None,
            None,
            Some("up"),
            Some("queue UX is good"),
            Some(&serde_json::json!({"view": "runs"})),
        )
        .expect("create");
        assert_eq!(f.rating.as_deref(), Some("up"));
        assert_eq!(FeedbackStore::count(&db).expect("count"), 1);
    }
}
