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
    (
        4,
        // Durable sessions, workspaces and session message queues
        // (M2-01, ADR-022). A session is the durable anchor runs execute
        // against (Cloud V4 status graph); a workspace is its file staging
        // area (NULL session_id allows pre-run staging before the session
        // exists; max_bytes enforces the upload quota); workspace_files
        // records provenance for every file; session_messages is the
        // pull-only queue delivered at safe turn boundaries (integer ids,
        // position-ordered, cancel-before-claim).
        r#"
        CREATE TABLE IF NOT EXISTS sessions (
            id          TEXT PRIMARY KEY,
            project_id  TEXT NOT NULL,
            status      TEXT NOT NULL,
            workspace_id TEXT,
            created_at  TEXT NOT NULL,
            updated_at  TEXT NOT NULL,
            FOREIGN KEY (workspace_id) REFERENCES workspaces(id)
        );
        CREATE INDEX IF NOT EXISTS idx_sessions_project
            ON sessions (project_id, created_at);

        CREATE TABLE IF NOT EXISTS workspaces (
            id          TEXT PRIMARY KEY,
            session_id  TEXT,
            name        TEXT,
            archived    INTEGER NOT NULL DEFAULT 0,
            max_bytes   INTEGER NOT NULL,
            created_at  TEXT NOT NULL,
            updated_at  TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_workspaces_session
            ON workspaces (session_id);

        CREATE TABLE IF NOT EXISTS workspace_files (
            id           TEXT PRIMARY KEY,
            workspace_id TEXT NOT NULL,
            path         TEXT NOT NULL,
            size         INTEGER NOT NULL,
            content_type TEXT,
            sha256       TEXT,
            provenance   TEXT NOT NULL,
            created_at   TEXT NOT NULL,
            UNIQUE (workspace_id, path),
            FOREIGN KEY (workspace_id) REFERENCES workspaces(id) ON DELETE CASCADE
        );

        CREATE TABLE IF NOT EXISTS session_messages (
            id            INTEGER PRIMARY KEY AUTOINCREMENT,
            session_id    TEXT NOT NULL,
            run_id        TEXT,
            mode          TEXT NOT NULL,
            status        TEXT NOT NULL,
            text          TEXT NOT NULL,
            attached_file_ids TEXT,
            needs_confirmation INTEGER NOT NULL DEFAULT 0,
            reason        TEXT,
            position      INTEGER NOT NULL,
            created_at    TEXT NOT NULL,
            dispatched_at TEXT,
            finished_at   TEXT,
            FOREIGN KEY (session_id) REFERENCES sessions(id)
        );
        CREATE INDEX IF NOT EXISTS idx_messages_session
            ON session_messages (session_id, status, position);
        "#,
    ),
    (
        5,
        // Cloud V4 compatibility surface (M2-02, ADR-023): sessions gain
        // the task/title/latest-run/metadata context the v4 SessionInfo
        // and BrowserSessionView require, plus real local registries for
        // network policies, pinned extensions and a feedback sink. All
        // ALTERs are idempotent-guarded (information_schema is absent in
        // SQLite, so pragma-based checks run per column).
        r#"
        ALTER TABLE runs ADD COLUMN model TEXT;
        ALTER TABLE runs ADD COLUMN task TEXT;
        ALTER TABLE sessions ADD COLUMN task TEXT;
        ALTER TABLE sessions ADD COLUMN title TEXT;
        ALTER TABLE sessions ADD COLUMN latest_run_id TEXT;
        ALTER TABLE sessions ADD COLUMN cost_cap_usd REAL;
        ALTER TABLE sessions ADD COLUMN metadata TEXT;

        CREATE TABLE IF NOT EXISTS network_policies (
            id            TEXT PRIMARY KEY,
            name          TEXT NOT NULL,
            default_action TEXT NOT NULL,
            allow         TEXT,
            block         TEXT,
            version       INTEGER NOT NULL DEFAULT 1,
            created_at    TEXT NOT NULL,
            updated_at    TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS proxy_providers (
            id               TEXT PRIMARY KEY,
            name             TEXT NOT NULL,
            kind             TEXT NOT NULL,
            url              TEXT NOT NULL DEFAULT '',
            username         TEXT,
            password         TEXT,
            country          TEXT,
            sticky           INTEGER NOT NULL DEFAULT 0,
            cost_per_gb_cents INTEGER,
            status           TEXT NOT NULL DEFAULT 'unknown',
            latency_ms       INTEGER,
            last_checked_at  TEXT,
            created_at       TEXT NOT NULL,
            updated_at       TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS integrations (
            provider         TEXT PRIMARY KEY,
            status           TEXT NOT NULL DEFAULT 'disconnected',
            state            TEXT,
            code_verifier    TEXT,
            scopes           TEXT,
            redirect_uri     TEXT,
            token_expires_at TEXT,
            updated_at       TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS webhooks (
            id         TEXT PRIMARY KEY,
            url        TEXT NOT NULL,
            secret     TEXT NOT NULL,
            events     TEXT NOT NULL DEFAULT '[]',
            format     TEXT NOT NULL DEFAULT 'json',
            enabled    INTEGER NOT NULL DEFAULT 1,
            created_at TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS webhook_deliveries (
            id              TEXT PRIMARY KEY,
            webhook_id      TEXT NOT NULL,
            event           TEXT NOT NULL,
            payload         TEXT NOT NULL,
            status          TEXT NOT NULL DEFAULT 'pending',
            attempts        INTEGER NOT NULL DEFAULT 0,
            next_attempt_at TEXT,
            response_code   INTEGER,
            last_error      TEXT,
            created_at      TEXT NOT NULL,
            updated_at      TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS extensions (
            id         TEXT PRIMARY KEY,
            name       TEXT NOT NULL,
            version    TEXT NOT NULL,
            sha256     TEXT NOT NULL,
            path       TEXT NOT NULL,
            size       INTEGER NOT NULL,
            enabled    INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS feedback (
            id         TEXT PRIMARY KEY,
            run_id     TEXT,
            session_id TEXT,
            rating     TEXT,
            comment    TEXT,
            payload    TEXT,
            created_at TEXT NOT NULL
        );
        "#,
    ),
    // M2-07 (ADR-028): durable share links — one row per session (the
    // SDK contract reuses the existing token on re-enable), unique
    // capability token, revocable flag and a nullable expiry.
    (
        6,
        r#"
        CREATE TABLE IF NOT EXISTS share_links (
            id          TEXT PRIMARY KEY,
            session_id  TEXT NOT NULL UNIQUE,
            share_token TEXT NOT NULL UNIQUE,
            is_active   INTEGER NOT NULL DEFAULT 1,
            view_count  INTEGER NOT NULL DEFAULT 0,
            expires_at  TEXT,
            created_at  TEXT NOT NULL,
            updated_at  TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_share_links_token ON share_links(share_token);
        "#,
    ),
    // M2-08 (ADR-029): durable challenge/CAPTCHA reports — the latest
    // row per session is the current state; handoff + solver routing
    // flags live on the row so operators see what was decided.
    (
        7,
        r#"
        CREATE TABLE IF NOT EXISTS challenge_reports (
            id               TEXT PRIMARY KEY,
            session_id       TEXT NOT NULL,
            kind             TEXT NOT NULL,
            signals_json     TEXT NOT NULL,
            page_url         TEXT,
            page_title       TEXT,
            handoff_requested INTEGER NOT NULL DEFAULT 0,
            solver_dispatched INTEGER NOT NULL DEFAULT 0,
            detected_at      TEXT NOT NULL,
            resolved_at      TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_challenge_reports_session
            ON challenge_reports(session_id, detected_at);
        "#,
    ),
    // M2-09 (ADR-030): the skill names selected for a run (JSON array
    // of registry names). Durable so the run record is self-describing.
    (
        8,
        r#"
        ALTER TABLE runs ADD COLUMN skills TEXT;
        "#,
    ),
    // M3-04 (ADR-037): approval engine rows — action-digest bound, one
    // row per human decision, lifecycle pending->granted->consumed (or
    // denied) enforced by conditional UPDATEs (see storage::approvals).
    (
        9,
        r#"
        CREATE TABLE IF NOT EXISTS approvals (
            id           TEXT PRIMARY KEY,
            run_id       TEXT NOT NULL,
            session_id   TEXT,
            action_kind  TEXT NOT NULL,
            action_digest TEXT NOT NULL,
            payload_json TEXT NOT NULL,
            reasons_json TEXT NOT NULL DEFAULT '[]',
            status       TEXT NOT NULL DEFAULT 'pending',
            created_at   TEXT NOT NULL,
            decided_at   TEXT,
            consumed_at  TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_approvals_run ON approvals(run_id, created_at);
        CREATE INDEX IF NOT EXISTS idx_approvals_status ON approvals(status);
        "#,
    ),
    // M3-05 (ADR-038): versioned immutable workflows + execution
    // cursors + cron/interval/webhook schedules. (name, version) is
    // UNIQUE — repair inserts version n+1, never updates.
    (
        10,
        r#"
        CREATE TABLE IF NOT EXISTS workflows (
            id             TEXT NOT NULL,
            name           TEXT NOT NULL,
            version        INTEGER NOT NULL,
            definition_json TEXT NOT NULL,
            source_run_id  TEXT,
            created_at     TEXT NOT NULL,
            PRIMARY KEY (name, version)
        );
        CREATE UNIQUE INDEX IF NOT EXISTS idx_workflows_id_version
            ON workflows(id, version);
        CREATE INDEX IF NOT EXISTS idx_workflows_source_run
            ON workflows(source_run_id);
        CREATE TABLE IF NOT EXISTS workflow_executions (
            id           TEXT PRIMARY KEY,
            workflow_id  TEXT NOT NULL,
            version      INTEGER NOT NULL,
            run_id       TEXT NOT NULL,
            status       TEXT NOT NULL,
            cursor       INTEGER NOT NULL DEFAULT 0,
            state_json   TEXT NOT NULL,
            created_at   TEXT NOT NULL,
            updated_at   TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_workflow_executions_wf
            ON workflow_executions(workflow_id, created_at);
        CREATE INDEX IF NOT EXISTS idx_workflow_executions_run
            ON workflow_executions(run_id);
        CREATE TABLE IF NOT EXISTS schedules (
            id             TEXT PRIMARY KEY,
            name           TEXT NOT NULL,
            kind           TEXT NOT NULL,
            spec_json      TEXT NOT NULL,
            workflow_id    TEXT NOT NULL,
            version        INTEGER NOT NULL,
            overlap_policy TEXT NOT NULL DEFAULT 'skip',
            enabled        INTEGER NOT NULL DEFAULT 1,
            webhook_token  TEXT UNIQUE,
            last_fired_at  TEXT,
            created_at     TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_schedules_wf ON schedules(workflow_id);
        "#,
    ),
    // M3-06 (ADR-039): multi-agent team orchestration. Specs validated
    // by the teams crate before insert; task rows carry waves;
    // artifact rows mirror the handoff ledger (produced | handoff).
    (
        11,
        r#"
        CREATE TABLE IF NOT EXISTS teams (
            id         TEXT PRIMARY KEY,
            name       TEXT NOT NULL,
            spec_json  TEXT NOT NULL,
            created_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS team_tasks (
            id           TEXT PRIMARY KEY,
            team_id      TEXT NOT NULL,
            task_id      TEXT NOT NULL,
            agent_name   TEXT NOT NULL,
            wave         INTEGER NOT NULL,
            status       TEXT NOT NULL DEFAULT 'pending',
            depends_json TEXT NOT NULL,
            updated_at   TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_team_tasks_team ON team_tasks(team_id, wave);
        CREATE TABLE IF NOT EXISTS team_artifacts (
            id                TEXT PRIMARY KEY,
            team_id           TEXT NOT NULL,
            artifact          TEXT NOT NULL,
            producer_task     TEXT NOT NULL,
            producer_agent    TEXT NOT NULL,
            consumer_task     TEXT,
            consumer_agent    TEXT,
            sha256            TEXT NOT NULL,
            workspace_file_id TEXT,
            kind              TEXT NOT NULL,
            created_at        TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_team_artifacts_team ON team_artifacts(team_id);
        "#,
    ),
    (
        12,
        // Multi-user IAM plane (M4-03, ADR-043). ALL timestamps are
        // BIGINT epoch-MILLISECONDS: expiry/liveness comparisons are
        // numeric and unconditionally correct, and the audit chain
        // hashes canonical, stable field values (no string-format
        // ambiguity). The audit hash chain is SHA-256 over the
        // canonical row + prev_hash — tamper-EVIDENT (any mutation
        // breaks verification); append-only by design.
        r#"
        CREATE TABLE IF NOT EXISTS iam_users (
            id            TEXT PRIMARY KEY,
            email         TEXT NOT NULL UNIQUE,
            display_name  TEXT NOT NULL DEFAULT '',
            password_hash TEXT,
            platform_admin INTEGER NOT NULL DEFAULT 0 CHECK (platform_admin IN (0,1)),
            status        TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active','disabled')),
            created_at    BIGINT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS iam_teams (
            id         TEXT PRIMARY KEY,
            name       TEXT NOT NULL UNIQUE,
            created_at BIGINT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS iam_memberships (
            user_id   TEXT NOT NULL REFERENCES iam_users(id),
            team_id   TEXT NOT NULL REFERENCES iam_teams(id),
            role      TEXT NOT NULL CHECK (role IN ('owner','admin','member','viewer')),
            PRIMARY KEY (user_id, team_id)
        );

        CREATE TABLE IF NOT EXISTS iam_api_tokens (
            id           TEXT PRIMARY KEY,
            user_id      TEXT NOT NULL REFERENCES iam_users(id),
            name         TEXT NOT NULL,
            token_hash   TEXT NOT NULL UNIQUE,
            scopes_json  TEXT NOT NULL DEFAULT '[]',
            created_at   BIGINT NOT NULL,
            expires_at   BIGINT,
            revoked_at   BIGINT,
            last_used_at BIGINT
        );

        CREATE TABLE IF NOT EXISTS iam_audit_log (
            seq         INTEGER PRIMARY KEY AUTOINCREMENT,
            ts_ms       BIGINT NOT NULL,
            actor_user  TEXT,
            actor_token TEXT,
            action      TEXT NOT NULL,
            resource    TEXT NOT NULL,
            detail_json TEXT NOT NULL DEFAULT '{}',
            prev_hash   TEXT NOT NULL,
            hash        TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS iam_usage_ledger (
            id      INTEGER PRIMARY KEY AUTOINCREMENT,
            ts_ms   BIGINT NOT NULL,
            user_id TEXT NOT NULL,
            team_id TEXT,
            kind    TEXT NOT NULL CHECK (kind IN ('runs','agent_tokens','browser_minutes')),
            amount  REAL NOT NULL,
            note    TEXT NOT NULL DEFAULT ''
        );

        CREATE TABLE IF NOT EXISTS iam_budgets (
            team_id      TEXT PRIMARY KEY REFERENCES iam_teams(id),
            monthly_limit REAL NOT NULL
        );
        "#,
    ),
    (
        13,
        // DEBT-04 (ADR-050): password reset + email verification +
        // rate limiting. `email_verified` defaults to VERIFIED —
        // today's behavior is exactly "the admin vouches for the
        // address", so no existing row may be silently locked out;
        // mint_email_verification is the explicit act of flipping a
        // user to pending. Reset/verification tokens store only their
        // SHA-256 hash (single-use, TTL). Rate limits are fixed-window
        // counters (no background sweeps; windows expire lazily).
        r#"
        ALTER TABLE iam_users ADD COLUMN email_verified INTEGER NOT NULL DEFAULT 1;

        CREATE TABLE IF NOT EXISTS iam_password_resets (
            token_hash TEXT PRIMARY KEY,
            user_id    TEXT NOT NULL REFERENCES iam_users(id),
            expires_at BIGINT NOT NULL,
            used_at    BIGINT,
            created_at BIGINT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS iam_email_verifications (
            token_hash TEXT PRIMARY KEY,
            user_id    TEXT NOT NULL REFERENCES iam_users(id),
            expires_at BIGINT NOT NULL,
            used_at    BIGINT,
            created_at BIGINT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS iam_rate_limits (
            bucket       TEXT PRIMARY KEY,
            window_start BIGINT NOT NULL,
            count        INTEGER NOT NULL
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
