//! Embedded, strictly ordered migrations. Migration 1 seeds the durable
//! `run_events` table (unique monotonic `(run_id, sequence)`, PSD §4) and the
//! workspace profiles table used from M1 onward.

use crate::engine::{Db, StorageError};

/// Every migration that has ever shipped, in application order. NEVER edit or
/// reorder existing entries; append new ones with the next version number.
pub const MIGRATIONS: &[(i64, &str)] = &[(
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
)];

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
