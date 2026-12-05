//! Embedded, strictly ordered migrations. Migration 1 seeds the durable
//! `run_events` table (unique monotonic `(run_id, sequence)`, PSD §4);
//! migration 2 seeds durable run rows; migration 3 seeds the profile
//! registry and profile→session linkage used from M1-08 onward.

use crate::engine::{Db, StorageError};

/// Every migration that has ever shipped, in application order. NEVER edit or
/// reorder existing entries; append new ones with the next version number.
pub const MIGRATIONS: &[(i64, &str)] = &[
    (
        1,
        r#"
        CREATE TABLE IF NOT EXISTS schema_migrations (
            version    INTEGER PRIMARY KEY,
            applied_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS run_events (
            run_id       TEXT    NOT NULL,
            sequence     INTEGER NOT NULL,
            occurred_at  TEXT    NOT NULL,
            kind         TEXT    NOT NULL,
            payload_json TEXT    NOT NULL,
            PRIMARY KEY (run_id, sequence)
        );
        CREATE INDEX IF NOT EXISTS idx_run_events_run_id
            ON run_events (run_id, sequence);
        "#,
    ),
    (
        2,
        // Durable run rows (PSD §4): execution status and task success are
        // NEVER collapsed — run_status, is_done, is_successful (nullable),
        // judgement, final_result, structured_output and usage persist
        // independently. Side-effecting creates carry a unique
        // (project_id, idempotency_key) pair; NULL keys are never unique.
        r#"
        CREATE TABLE IF NOT EXISTS runs (
            id                TEXT PRIMARY KEY,
            project_id        TEXT    NOT NULL,
            session_id        TEXT    NOT NULL,
            idempotency_key   TEXT,
            run_status        TEXT    NOT NULL DEFAULT 'created',
            is_done           INTEGER NOT NULL DEFAULT 0,
            is_successful     INTEGER,
            judgement         TEXT,
            final_result      TEXT,
            structured_output TEXT,
            usage             TEXT,
            created_at        TEXT    NOT NULL,
            updated_at        TEXT    NOT NULL,
            UNIQUE (project_id, idempotency_key)
        );
        CREATE INDEX IF NOT EXISTS idx_runs_project
            ON runs (project_id, created_at);
        "#,
    ),
    (
        3,
        // Profile registry (PSD §3.3, M1-08): one row per persistent
        // Chromium profile. `current_version` is the snapshot version the
        // CAS commit protocol advances; `chrome_kind` records whether the
        // profile runs on managed Chromium-for-Testing or the operator's
        // local Chrome copy (which always surfaces an explicit warning).
        // `profile_sessions` links profiles to the sessions that used them
        // (one live working copy per session; unique pair, re-link updates
        // used_at and the snapshot version the session cloned).
        r#"
        CREATE TABLE IF NOT EXISTS profiles (
            id              TEXT PRIMARY KEY,
            name            TEXT    NOT NULL,
            current_version INTEGER NOT NULL DEFAULT 0,
            chrome_kind     TEXT    NOT NULL DEFAULT 'managed_chromium',
            last_used_at    TEXT,
            created_at      TEXT    NOT NULL,
            updated_at      TEXT    NOT NULL
        );
        CREATE TABLE IF NOT EXISTS profile_sessions (
            profile_id       TEXT NOT NULL REFERENCES profiles(id),
            session_id       TEXT NOT NULL,
            snapshot_version INTEGER NOT NULL,
            used_at          TEXT NOT NULL,
            PRIMARY KEY (profile_id, session_id)
        );
        "#,
    ),
];

/// Apply all pending migrations inside one transaction per migration.
pub fn apply(db: &Db) -> Result<(), StorageError> {
    db.with_conn(|conn| {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
                version    INTEGER PRIMARY KEY,
                applied_at TEXT NOT NULL
            );",
        )?;
        for (version, sql) in MIGRATIONS {
            let done: i64 = conn.query_row(
                "SELECT COUNT(*) FROM schema_migrations WHERE version = ?1",
                [version],
                |r| r.get(0),
            )?;
            if done == 1 {
                continue;
            }
            conn.execute_batch(&format!("BEGIN; {sql} COMMIT;"))
                .map_err(|e| StorageError::Migration(format!("migration {version}: {e}")))?;
            conn.execute(
                "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
                rusqlite::params![version, chrono::Utc::now().to_rfc3339()],
            )
            .map_err(|e| StorageError::Migration(format!("record migration {version}: {e}")))?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrations_apply_and_reapply_is_idempotent() {
        let db = Db::open_in_memory().expect("db");
        apply(&db).expect("first apply");
        apply(&db).expect("second apply is a no-op");
        let n: i64 = db
            .with_conn(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM schema_migrations WHERE version = 1",
                    [],
                    |r| r.get(0),
                )?)
            })
            .expect("count");
        assert_eq!(n, 1);
    }

    #[test]
    fn run_events_table_enforces_monotonic_pair() {
        let db = Db::open_in_memory().expect("db");
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO run_events (run_id, sequence, occurred_at, kind, payload_json)
                 VALUES ('r1', 1, '2026-01-01T00:00:00Z', 'run_created', '{}')",
                [],
            )?;
            // Same (run_id, sequence) is rejected by the composite primary key.
            let dup = conn.execute(
                "INSERT INTO run_events (run_id, sequence, occurred_at, kind, payload_json)
                 VALUES ('r1', 1, '2026-01-01T00:00:01Z', 'run_failed', '{}')",
                [],
            );
            assert!(dup.is_err(), "duplicate (run_id, sequence) must violate PK");
            // Same sequence for a different run is fine.
            conn.execute(
                "INSERT INTO run_events (run_id, sequence, occurred_at, kind, payload_json)
                 VALUES ('r2', 1, '2026-01-01T00:00:02Z', 'run_created', '{}')",
                [],
            )?;
            Ok(())
        })
        .expect("event rows");
    }
}
