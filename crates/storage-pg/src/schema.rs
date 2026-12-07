//! PostgreSQL DDL for the durable core — the byte-for-byte semantic
//! equivalent of SQLite migrations 0001 (run_events) + 0002 (runs),
//! kept INSIDE the adapter crate so the desktop `storage` crate ships
//! no PostgreSQL strings (ADR-041 §1).

/// `(version, ddl)` pairs, applied idempotently by `PgStore::migrate`.
pub const MIGRATIONS: &[(i64, &str)] = &[
    (
        1,
        // run_events: durable transactional event log (PSD §4). The
        // PRIMARY KEY (run_id, sequence) enforces append-only order.
        "CREATE TABLE IF NOT EXISTS run_events (
             run_id       TEXT    NOT NULL,
             sequence     BIGINT  NOT NULL,
             occurred_at  TEXT    NOT NULL,
             kind         TEXT    NOT NULL,
             payload_json TEXT    NOT NULL,
             PRIMARY KEY (run_id, sequence)
         );
         CREATE INDEX IF NOT EXISTS idx_run_events_run_id
             ON run_events (run_id, sequence);",
    ),
    (
        2,
        // runs (PSD §4): execution status and task success are NEVER
        // collapsed — run_status, is_done, is_successful (nullable),
        // judgement, final_result, structured_output and usage persist
        // separately; UNIQUE (project_id, idempotency_key) gives the
        // create-or-get idempotency. The model/task/skills columns that
        // SQLite gained via later ALTERs (v4 RunSummary, M3-06 skills)
        // are folded in: a fresh PG install has no legacy to migrate.
        "CREATE TABLE IF NOT EXISTS runs (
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
             model             TEXT,
             task              TEXT,
             skills            TEXT,
             created_at        TEXT    NOT NULL,
             updated_at        TEXT    NOT NULL,
             UNIQUE (project_id, idempotency_key)
         );
         CREATE INDEX IF NOT EXISTS idx_runs_project
             ON runs (project_id, created_at);",
    ),
];
