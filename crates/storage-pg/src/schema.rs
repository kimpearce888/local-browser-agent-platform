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
             is_done           BIGINT  NOT NULL DEFAULT 0,
             is_successful     BIGINT,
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
    (
        3,
        // Cluster coordinator plane (M4-02, ADR-042). Time fields are
        // BIGINT epoch-MILLISECONDS, not TEXT RFC3339: expiry and
        // liveness decisions compare timestamps in SQL, and lexicographic
        // TEXT comparison is only correct when every writer uses one
        // offset — numeric millis are correct unconditionally. The fence
        // token comes from a dedicated PostgreSQL SEQUENCE, strictly
        // monotonic per database across coordinator restarts: a
        // re-acquired lease always fences the previous holder's
        // side effects (crash safety by monotonicity, not trust).
        "CREATE SEQUENCE IF NOT EXISTS cluster_fence_seq;

         CREATE TABLE IF NOT EXISTS cluster_enrollment_tokens (
             token       TEXT PRIMARY KEY,
             expires_at  BIGINT NOT NULL,
             used_by     TEXT,
             created_at  BIGINT NOT NULL
         );

         CREATE TABLE IF NOT EXISTS cluster_workers (
             id            TEXT PRIMARY KEY,
             name          TEXT NOT NULL UNIQUE,
             capabilities  TEXT NOT NULL DEFAULT '[]',
             status        TEXT NOT NULL DEFAULT 'active',
             last_seen_at  BIGINT NOT NULL,
             enrolled_at   BIGINT NOT NULL,
             drained_at    BIGINT
         );

         CREATE TABLE IF NOT EXISTS cluster_leases (
             resource     TEXT PRIMARY KEY,
             owner        TEXT NOT NULL,
             fence        BIGINT NOT NULL,
             expires_at   BIGINT NOT NULL,
             released_at  BIGINT
         );

         CREATE INDEX IF NOT EXISTS idx_cluster_workers_status
             ON cluster_workers (status, last_seen_at);",
    ),
];
