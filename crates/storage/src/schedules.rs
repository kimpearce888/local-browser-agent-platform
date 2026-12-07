//! Cron/interval/webhook schedule persistence (PSD §3.5 / M3-05,
//! ADR-038). The schedule math lives in workflow-engine (pure); this
//! store only persists rows and advances `last_fired_at` inside the
//! tick, per overlap policy.

use rusqlite::OptionalExtension;

use workflow_engine::cron::{OverlapPolicy, ScheduleSpec};

use crate::engine::{Db, StorageError};

fn storage_err(e: impl std::fmt::Display, what: &str) -> StorageError {
    StorageError::Invariant(format!("{what}: {e}"))
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ScheduleRow {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub spec_json: String,
    pub workflow_id: String,
    pub version: i64,
    pub overlap_policy: String,
    pub enabled: bool,
    pub webhook_token: Option<String>,
    pub last_fired_at: Option<String>,
    pub created_at: String,
}

fn row_from(row: &rusqlite::Row<'_>) -> rusqlite::Result<ScheduleRow> {
    Ok(ScheduleRow {
        id: row.get("id")?,
        name: row.get("name")?,
        kind: row.get("kind")?,
        spec_json: row.get("spec_json")?,
        workflow_id: row.get("workflow_id")?,
        version: row.get("version")?,
        overlap_policy: row.get("overlap_policy")?,
        enabled: row.get::<_, i64>("enabled")? == 1,
        webhook_token: row.get("webhook_token")?,
        last_fired_at: row.get("last_fired_at")?,
        created_at: row.get("created_at")?,
    })
}

pub struct ScheduleStore;

impl ScheduleStore {
    /// Create a schedule. Cron specs are validated at write time (a
    /// schedule that would never parse is never stored); webhook
    /// schedules get an opaque capability token.
    pub fn create(
        db: &Db,
        id: &str,
        name: &str,
        spec: &ScheduleSpec,
        workflow_id: &str,
        version: i64,
        overlap_policy: OverlapPolicy,
    ) -> Result<ScheduleRow, StorageError> {
        // Validate the spec by round-tripping through the engine.
        if let ScheduleSpec::Cron { expr } = spec {
            workflow_engine::cron::parse_cron(expr)
                .map_err(|e| StorageError::Invariant(format!("invalid cron: {e}")))?;
        }
        let now = chrono::Utc::now().to_rfc3339();
        let spec_json =
            serde_json::to_string(spec).map_err(|e| storage_err(e, "spec serialization"))?;
        let kind = match spec {
            ScheduleSpec::Cron { .. } => "cron",
            ScheduleSpec::Interval { .. } => "interval",
            ScheduleSpec::Webhook => "webhook",
        };
        let webhook_token = match spec {
            ScheduleSpec::Webhook => Some(format!("whk-{}", uuid::Uuid::now_v7())),
            _ => None,
        };
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO schedules (id, name, kind, spec_json, workflow_id, version,
                    overlap_policy, enabled, webhook_token, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8, ?9)",
                rusqlite::params![
                    id,
                    name,
                    kind,
                    spec_json,
                    workflow_id,
                    version,
                    match overlap_policy {
                        OverlapPolicy::Skip => "skip",
                        OverlapPolicy::Allow => "allow",
                        OverlapPolicy::Queue => "queue",
                    },
                    webhook_token,
                    now
                ],
            )
            .map_err(|e| storage_err(e, "schedule insert"))?;
            // Read back INSIDE the same guard — Db's mutex is
            // non-reentrant; Self::get here would deadlock (the M3-04
            // pitfall, repeated and re-caught by the hanging battery).
            conn.query_row(
                "SELECT id, name, kind, spec_json, workflow_id, version, overlap_policy,
                        enabled, webhook_token, last_fired_at, created_at
                 FROM schedules WHERE id = ?1",
                [id],
                row_from,
            )
            .optional()
            .map_err(|e| storage_err(e, "schedule readback"))?
            .ok_or_else(|| {
                StorageError::Invariant("schedule row vanished after insert".to_string())
            })
        })
    }

    pub fn get(db: &Db, id: &str) -> Result<Option<ScheduleRow>, StorageError> {
        db.with_conn(|conn| {
            conn.query_row(
                "SELECT id, name, kind, spec_json, workflow_id, version, overlap_policy,
                        enabled, webhook_token, last_fired_at, created_at
                 FROM schedules WHERE id = ?1",
                [id],
                row_from,
            )
            .optional()
            .map_err(|e| storage_err(e, "schedule get"))
        })
    }

    pub fn get_by_webhook_token(db: &Db, token: &str) -> Result<Option<ScheduleRow>, StorageError> {
        db.with_conn(|conn| {
            conn.query_row(
                "SELECT id, name, kind, spec_json, workflow_id, version, overlap_policy,
                        enabled, webhook_token, last_fired_at, created_at
                 FROM schedules WHERE webhook_token = ?1 AND kind = 'webhook'",
                [token],
                row_from,
            )
            .optional()
            .map_err(|e| storage_err(e, "schedule by token"))
        })
    }

    pub fn list(db: &Db) -> Result<Vec<ScheduleRow>, StorageError> {
        db.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT id, name, kind, spec_json, workflow_id, version, overlap_policy,
                            enabled, webhook_token, last_fired_at, created_at
                     FROM schedules ORDER BY created_at, id",
                )
                .map_err(|e| storage_err(e, "schedule list prepare"))?;
            let rows = stmt
                .query_map([], row_from)
                .map_err(|e| storage_err(e, "schedule list query"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| storage_err(e, "schedule list read"))?;
            Ok(rows)
        })
    }

    pub fn set_enabled(db: &Db, id: &str, enabled: bool) -> Result<bool, StorageError> {
        db.with_conn(|conn| {
            let n = conn
                .execute(
                    "UPDATE schedules SET enabled = ?2 WHERE id = ?1",
                    rusqlite::params![id, i64::from(enabled)],
                )
                .map_err(|e| storage_err(e, "schedule enable"))?;
            Ok(n == 1)
        })
    }

    pub fn delete(db: &Db, id: &str) -> Result<bool, StorageError> {
        db.with_conn(|conn| {
            let n = conn
                .execute("DELETE FROM schedules WHERE id = ?1", [id])
                .map_err(|e| storage_err(e, "schedule delete"))?;
            Ok(n == 1)
        })
    }

    /// Advance `last_fired_at` (the tick's write; monotonic guard:
    /// never moves backwards if two ticks race).
    pub fn mark_fired(db: &Db, id: &str, at: &str) -> Result<bool, StorageError> {
        db.with_conn(|conn| {
            let n = conn
                .execute(
                    "UPDATE schedules SET last_fired_at = ?2
                     WHERE id = ?1 AND (last_fired_at IS NULL OR last_fired_at < ?2)",
                    rusqlite::params![id, at],
                )
                .map_err(|e| storage_err(e, "schedule mark_fired"))?;
            Ok(n == 1)
        })
    }

    pub fn spec_of(row: &ScheduleRow) -> Result<ScheduleSpec, StorageError> {
        serde_json::from_str(&row.spec_json).map_err(|e| storage_err(e, "spec deserialization"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Db {
        Db::open_in_memory().expect("db")
    }

    #[test]
    fn create_requires_a_parsable_cron_and_issues_webhook_tokens() {
        let db = db();
        let bad = ScheduleSpec::Cron {
            expr: "* * * *".to_string(),
        };
        assert!(
            ScheduleStore::create(&db, "s-bad", "x", &bad, "wf-1", 1, OverlapPolicy::Skip).is_err()
        );
        let good = ScheduleSpec::Cron {
            expr: "*/5 * * * *".to_string(),
        };
        let row =
            ScheduleStore::create(&db, "s-1", "every5", &good, "wf-1", 1, OverlapPolicy::Queue)
                .expect("row");
        assert_eq!(row.kind, "cron");
        assert_eq!(row.overlap_policy, "queue");
        assert!(row.enabled);
        assert!(row.webhook_token.is_none());

        let hook = ScheduleSpec::Webhook;
        let row = ScheduleStore::create(&db, "s-2", "hook", &hook, "wf-1", 1, OverlapPolicy::Skip)
            .expect("row");
        let token = row.webhook_token.clone().expect("token");
        assert!(token.starts_with("whk-"));
        assert!(ScheduleStore::get_by_webhook_token(&db, &token)
            .expect("by token")
            .is_some());
        assert!(ScheduleStore::get_by_webhook_token(&db, "whk-nope")
            .expect("by token")
            .is_none());
    }

    #[test]
    fn enable_delete_and_monotonic_mark_fired() {
        let db = db();
        let spec = ScheduleSpec::Interval { seconds: 60 };
        ScheduleStore::create(&db, "s-m", "m", &spec, "wf-1", 1, OverlapPolicy::Skip).expect("row");
        assert!(ScheduleStore::mark_fired(&db, "s-m", "2026-03-10T09:00:00Z").expect("mark"));
        assert!(
            !ScheduleStore::mark_fired(&db, "s-m", "2026-03-10T08:00:00Z").expect("mark"),
            "backwards fire must not move last_fired_at"
        );
        assert_eq!(
            ScheduleStore::get(&db, "s-m")
                .expect("get")
                .expect("row")
                .last_fired_at,
            Some("2026-03-10T09:00:00Z".to_string())
        );
        assert!(ScheduleStore::set_enabled(&db, "s-m", false).expect("enable"));
        assert!(
            !ScheduleStore::get(&db, "s-m")
                .expect("get")
                .expect("row")
                .enabled
        );
        assert!(ScheduleStore::delete(&db, "s-m").expect("delete"));
        assert!(ScheduleStore::get(&db, "s-m").expect("get").is_none());
        assert!(!ScheduleStore::delete(&db, "s-m").expect("delete again"));
    }
}
