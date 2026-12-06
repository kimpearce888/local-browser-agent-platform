//! Durable run rows (PSD §4) with idempotent side-effecting creates.
//!
//! Execution status and task success are NEVER collapsed: `run_status`,
//! `is_done`, `is_successful` (nullable), `judgement`, `final_result`,
//! `structured_output` and `usage` persist independently, each with its own
//! setter. Create-or-get is atomic on `UNIQUE (project_id, idempotency_key)`.

use core_domain::{DomainError, LbapId, RunState};
use rusqlite::{Connection, OptionalExtension};

use crate::engine::{Db, StorageError};

/// One durable run, mirroring the `runs` table 1:1.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RunRow {
    pub id: LbapId,
    pub project_id: LbapId,
    pub session_id: LbapId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    pub run_status: RunState,
    pub is_done: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_successful: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub judgement: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub final_result: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured_output: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<serde_json::Value>,
    /// Model id requested at run creation (v4 `RunSummary.model`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Task text (v4 `RunSummary.task`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Outcome of an idempotent create.
#[derive(Debug, Clone, PartialEq)]
pub struct Created<T> {
    pub record: T,
    /// True when this call inserted the row; false when an existing row was
    /// returned because the caller retried with the same idempotency key.
    pub created: bool,
}

/// Store for durable run rows.
pub struct RunStore;

impl RunStore {
    /// Create a run, or return the existing run when `idempotency_key` was
    /// already used for this project (atomic on the unique pair).
    pub fn create(
        db: &Db,
        project_id: LbapId,
        session_id: LbapId,
        idempotency_key: Option<&str>,
    ) -> Result<Created<RunRow>, StorageError> {
        let run_id = LbapId::generate();
        let project = project_id.to_string();
        let session = session_id.to_string();
        let now = chrono::Utc::now().to_rfc3339();
        let inserted = db.with_conn(|conn| {
            conn.execute(
                "INSERT OR IGNORE INTO runs
                     (id, project_id, session_id, idempotency_key,
                      run_status, is_done, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 'created', 0, ?5, ?5)",
                rusqlite::params![run_id.to_string(), project, session, idempotency_key, now],
            )?;
            Ok(conn.changes() == 1)
        })?;
        if inserted {
            let row = Self::get(db, run_id)?.expect("just-inserted row must exist");
            Ok(Created {
                record: row,
                created: true,
            })
        } else {
            // Fetch the pre-existing row for this (project, key) pair.
            let existing = db.with_conn(|conn| {
                query_row(
                    conn,
                    "SELECT * FROM runs WHERE project_id = ?1 AND idempotency_key = ?2",
                    rusqlite::params![project, idempotency_key],
                )
            })?;
            match existing {
                Some(row) => Ok(Created {
                    record: row,
                    created: false,
                }),
                None => Err(StorageError::Invariant(
                    "INSERT OR IGNORE ignored but no existing row matched — corrupt unique index"
                        .to_string(),
                )),
            }
        }
    }

    /// Fetch one run.
    pub fn get(db: &Db, run_id: LbapId) -> Result<Option<RunRow>, StorageError> {
        let id = run_id.to_string();
        db.with_conn(|conn| query_row(conn, "SELECT * FROM runs WHERE id = ?1", [&id]))
    }

    /// List runs newest-first, optionally scoped to one project
    /// (M1-10 read model for the Runs view). `limit` is clamped to
    /// 1..=500 so a fat finger cannot dump the whole history.
    pub fn list(
        db: &Db,
        project: Option<&LbapId>,
        limit: u32,
    ) -> Result<Vec<RunRow>, StorageError> {
        let limit = limit.clamp(1, 500);
        db.with_conn(|conn| {
            let mut stmt = conn.prepare(match project {
                Some(_) => {
                    "SELECT * FROM runs WHERE project_id = ?1 ORDER BY created_at DESC LIMIT ?2"
                }
                None => "SELECT * FROM runs ORDER BY created_at DESC LIMIT ?1",
            })?;
            let rows = match project {
                Some(p) => {
                    let pid = p.to_string();
                    let lim = i64::from(limit);
                    stmt.query_map(rusqlite::params![pid, lim], row_to_run)?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                }
                None => {
                    let lim = i64::from(limit);
                    stmt.query_map(rusqlite::params![lim], row_to_run)?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                }
            };
            Ok(rows)
        })
    }

    /// Advance a run's status through the legal graph; sets `is_done` for
    /// terminal states and stamps `updated_at`. The run's event stream should
    /// record the same transition (supervisor's job, M1-05).
    pub fn transition(db: &Db, run_id: LbapId, next: RunState) -> Result<RunRow, StorageError> {
        let row = Self::get(db, run_id)?
            .ok_or_else(|| StorageError::Invariant(format!("run {run_id} not found")))?;
        let mut state = row.run_status;
        state
            .transition(next)
            .map_err(|e: DomainError| StorageError::Invariant(e.to_string()))?;
        let is_done = state.is_terminal();
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE runs SET run_status = ?1, is_done = ?2, updated_at = ?3 WHERE id = ?4",
                rusqlite::params![
                    state.to_string(),
                    i64::from(is_done),
                    chrono::Utc::now().to_rfc3339(),
                    run_id.to_string()
                ],
            )?;
            Ok(())
        })?;
        Ok(Self::get(db, run_id)?.expect("row just updated"))
    }

    /// Record the requested model id (v4 `RunSummary.model`).
    pub fn set_model(db: &Db, run_id: LbapId, model: &str) -> Result<(), StorageError> {
        Self::set_column(db, run_id, "model", Some(model.to_string()))
    }

    /// Record the task text (v4 `RunSummary.task`).
    pub fn set_task(db: &Db, run_id: LbapId, task: &str) -> Result<(), StorageError> {
        Self::set_column(db, run_id, "task", Some(task.to_string()))
    }

    /// Record the skill names selected for this run (M2-09, ADR-030)
    /// as a JSON array string.
    pub fn set_skills(db: &Db, run_id: LbapId, names: &[String]) -> Result<(), StorageError> {
        let json =
            serde_json::to_string(names).map_err(|e| StorageError::Invariant(e.to_string()))?;
        Self::set_column(db, run_id, "skills", Some(json))
    }

    /// The run's selected skill names (honest None when never set).
    pub fn skills(db: &Db, run_id: LbapId) -> Result<Option<Vec<String>>, StorageError> {
        let id = run_id.to_string();
        let raw: Option<Option<String>> = db.with_conn(|conn| {
            conn.query_row(
                "SELECT skills FROM runs WHERE id = ?1",
                rusqlite::params![id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()
            .map_err(StorageError::from)
        })?;
        match raw {
            None | Some(None) => Ok(None),
            Some(Some(text)) => serde_json::from_str(&text)
                .map(Some)
                .map_err(|e| StorageError::Invariant(format!("skills json: {e}"))),
        }
    }

    /// Record the agent's final result text (does NOT touch `run_status`).
    pub fn set_final_result(
        db: &Db,
        run_id: LbapId,
        final_result: &str,
    ) -> Result<(), StorageError> {
        Self::set_column(db, run_id, "final_result", Some(final_result.to_string()))
    }

    /// Record structured output JSON (does NOT touch `run_status`).
    pub fn set_structured_output(
        db: &Db,
        run_id: LbapId,
        structured_output: &serde_json::Value,
    ) -> Result<(), StorageError> {
        let json = serde_json::to_string(structured_output)
            .map_err(|e| StorageError::Invariant(e.to_string()))?;
        Self::set_column(db, run_id, "structured_output", Some(json))
    }

    /// Record the independent completion judge's verdict (PSD §3.1: judge
    /// runs post-run on a separate model; verdict never gates execution).
    pub fn set_judgement(
        db: &Db,
        run_id: LbapId,
        judgement: &serde_json::Value,
    ) -> Result<(), StorageError> {
        let json =
            serde_json::to_string(judgement).map_err(|e| StorageError::Invariant(e.to_string()))?;
        Self::set_column(db, run_id, "judgement", Some(json))
    }

    /// Record usage (tokens/steps/cost-free local metrics) JSON.
    pub fn set_usage(
        db: &Db,
        run_id: LbapId,
        usage: &serde_json::Value,
    ) -> Result<(), StorageError> {
        let json =
            serde_json::to_string(usage).map_err(|e| StorageError::Invariant(e.to_string()))?;
        Self::set_column(db, run_id, "usage", Some(json))
    }

    /// Set `is_successful` (nullable: None = task outcome not yet judged).
    pub fn set_is_successful(
        db: &Db,
        run_id: LbapId,
        successful: Option<bool>,
    ) -> Result<(), StorageError> {
        db.with_conn(|conn| {
            let affected = match successful {
                Some(v) => conn.execute(
                    "UPDATE runs SET is_successful = ?1, updated_at = ?2 WHERE id = ?3",
                    rusqlite::params![
                        i64::from(v),
                        chrono::Utc::now().to_rfc3339(),
                        run_id.to_string()
                    ],
                )?,
                None => conn.execute(
                    "UPDATE runs SET is_successful = NULL, updated_at = ?1 WHERE id = ?2",
                    rusqlite::params![chrono::Utc::now().to_rfc3339(), run_id.to_string()],
                )?,
            };
            if affected == 0 {
                return Err(StorageError::Invariant(format!("run {run_id} not found")));
            }
            Ok(())
        })
    }

    /// ZDR secure purge of one run's row AND its events, then WAL checkpoint
    /// (TRUNCATE) + VACUUM (PSD §3.4 / PITFALLS #7).
    pub fn zdr_purge(db: &Db, run_id: LbapId) -> Result<usize, StorageError> {
        let id = run_id.to_string();
        db.with_conn(|conn| {
            conn.execute("DELETE FROM run_events WHERE run_id = ?1", [&id])?;
            let deleted = conn.execute("DELETE FROM runs WHERE id = ?1", [&id])?;
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;")?;
            Ok(deleted)
        })
    }

    fn set_column(
        db: &Db,
        run_id: LbapId,
        column: &str,
        value: Option<String>,
    ) -> Result<(), StorageError> {
        // Column names come only from the fixed call sites above — never user
        // input — so the identifier interpolation here is safe.
        const ALLOWED: &[&str] = &[
            "final_result",
            "structured_output",
            "judgement",
            "usage",
            "model",
            "task",
            "skills",
        ];
        if !ALLOWED.contains(&column) {
            return Err(StorageError::Invariant(format!("unknown column {column}")));
        }
        db.with_conn(|conn| {
            let affected = conn.execute(
                &format!("UPDATE runs SET {column} = ?1, updated_at = ?2 WHERE id = ?3"),
                rusqlite::params![value, chrono::Utc::now().to_rfc3339(), run_id.to_string()],
            )?;
            if affected == 0 {
                return Err(StorageError::Invariant(format!("run {run_id} not found")));
            }
            Ok(())
        })
    }
}

fn query_row(
    conn: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Option<RunRow>, StorageError> {
    conn.query_row(sql, params, row_to_run)
        .optional()
        .map_err(StorageError::from)
}

fn row_to_run(row: &rusqlite::Row<'_>) -> Result<RunRow, rusqlite::Error> {
    let id: String = row.get("id")?;
    let project: String = row.get("project_id")?;
    let session: String = row.get("session_id")?;
    let status: String = row.get("run_status")?;
    let is_done: i64 = row.get("is_done")?;
    let is_successful: Option<i64> = row.get("is_successful")?;
    let judgement: Option<String> = row.get("judgement")?;
    let structured: Option<String> = row.get("structured_output")?;
    let usage: Option<String> = row.get("usage")?;
    let model: Option<String> = row.get("model")?;
    let task: Option<String> = row.get("task")?;
    let parse_json = |raw: Option<String>| -> Result<Option<serde_json::Value>, rusqlite::Error> {
        raw.map(|s| serde_json::from_str(&s))
            .transpose()
            .map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })
    };
    let state = status.parse::<RunState>().map_err(|e: String| {
        rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::other(e)),
        )
    })?;
    Ok(RunRow {
        id: LbapId::parse(&id).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(
                0,
                rusqlite::types::Type::Text,
                Box::new(std::io::Error::other(e.to_string())),
            )
        })?,
        project_id: LbapId::parse(&project).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(
                0,
                rusqlite::types::Type::Text,
                Box::new(std::io::Error::other(e.to_string())),
            )
        })?,
        session_id: LbapId::parse(&session).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(
                0,
                rusqlite::types::Type::Text,
                Box::new(std::io::Error::other(e.to_string())),
            )
        })?,
        idempotency_key: row.get("idempotency_key")?,
        run_status: state,
        is_done: is_done == 1,
        is_successful: is_successful.map(|v| v == 1),
        judgement: parse_json(judgement)?,
        final_result: row.get("final_result")?,
        structured_output: parse_json(structured)?,
        usage: parse_json(usage)?,
        model,
        task,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::EventStore;
    use core_domain::EventKind;

    fn db() -> Db {
        Db::open_in_memory().expect("db")
    }

    #[test]
    fn create_run_defaults_and_get_roundtrip() {
        let db = db();
        let project = LbapId::generate();
        let session = LbapId::generate();
        let created = RunStore::create(&db, project, session, None).expect("create");
        assert!(created.created);
        let run = &created.record;
        assert_eq!(run.run_status, RunState::Created);
        assert!(!run.is_done);
        assert_eq!(run.is_successful, None);
        assert_eq!(run.judgement, None);
        assert_eq!(run.final_result, None);
        assert_eq!(run.structured_output, None);
        assert_eq!(run.usage, None);
        let fetched = RunStore::get(&db, run.id).expect("get").expect("exists");
        assert_eq!(fetched, created.record);
        assert!(RunStore::get(&db, LbapId::generate())
            .expect("get")
            .is_none());
    }

    #[test]
    fn list_orders_newest_first_and_scopes_by_project() {
        let db = db();
        let project_a = LbapId::generate();
        let project_b = LbapId::generate();
        let session = LbapId::generate();
        let mut ids = Vec::new();
        for project in [project_a, project_a, project_b] {
            let run = RunStore::create(&db, project, session, None)
                .expect("create")
                .record;
            ids.push(run.id);
        }
        let all = RunStore::list(&db, None, 100).expect("list all");
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].id, ids[2], "newest first");
        let scoped = RunStore::list(&db, Some(&project_a), 100).expect("list scoped");
        assert_eq!(scoped.len(), 2);
        assert!(scoped.iter().all(|r| r.project_id == project_a));
        // Limit clamped and honored.
        let one = RunStore::list(&db, None, 1).expect("list 1");
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].id, ids[2]);
        let zero = RunStore::list(&db, None, 0).expect("list clamped");
        assert_eq!(zero.len(), 1, "limit 0 clamps to 1");
        let empty = RunStore::list(&db, Some(&LbapId::generate()), 50).expect("empty");
        assert!(empty.is_empty());
    }

    #[test]
    fn idempotency_key_returns_same_row_on_retry() {
        let db = db();
        let project = LbapId::generate();
        let session = LbapId::generate();
        let first =
            RunStore::create(&db, project, session, Some("client-order-1")).expect("first create");
        assert!(first.created);
        // A retry with the same key returns the SAME row, marked not-created.
        let retry =
            RunStore::create(&db, project, session, Some("client-order-1")).expect("retry create");
        assert!(!retry.created);
        assert_eq!(retry.record.id, first.record.id);
        // A different key creates a genuinely new run.
        let second =
            RunStore::create(&db, project, session, Some("client-order-2")).expect("second create");
        assert!(second.created);
        assert_ne!(second.record.id, first.record.id);
    }

    #[test]
    fn idempotency_keys_are_scoped_per_project() {
        let db = db();
        let p1 = LbapId::generate();
        let p2 = LbapId::generate();
        let session = LbapId::generate();
        let a = RunStore::create(&db, p1, session, Some("same-key")).expect("p1");
        let b = RunStore::create(&db, p2, session, Some("same-key")).expect("p2");
        assert!(a.created && b.created);
        assert_ne!(a.record.id, b.record.id);
    }

    #[test]
    fn transitions_enforce_graph_and_set_is_done() {
        let db = db();
        let run = RunStore::create(&db, LbapId::generate(), LbapId::generate(), None)
            .expect("create")
            .record;
        let run = RunStore::transition(&db, run.id, RunState::Validating).expect("to validating");
        assert_eq!(run.run_status, RunState::Validating);
        assert!(!run.is_done);
        let run = RunStore::transition(&db, run.id, RunState::Queued).expect("to queued");
        let run =
            RunStore::transition(&db, run.id, RunState::Provisioning).expect("to provisioning");
        let run = RunStore::transition(&db, run.id, RunState::Running).expect("to running");
        let run = RunStore::transition(&db, run.id, RunState::AwaitingHuman).expect("HIL");
        // Human lease acquired -> resume, then complete.
        let run = RunStore::transition(&db, run.id, RunState::Running).expect("resume");
        let run = RunStore::transition(&db, run.id, RunState::Completed).expect("complete");
        assert!(run.is_done, "terminal state must set is_done");
        // Illegal jump is rejected by the domain graph and NOT persisted.
        let err = RunStore::transition(&db, run.id, RunState::Running)
            .expect_err("terminal absorbs nothing");
        assert!(err.to_string().contains("illegal state transition"));
        let unchanged = RunStore::get(&db, run.id).expect("get").expect("exists");
        assert_eq!(unchanged.run_status, RunState::Completed);
    }

    #[test]
    fn interrupted_is_not_done_but_recovery_is() {
        let db = db();
        let run = RunStore::create(&db, LbapId::generate(), LbapId::generate(), None)
            .expect("create")
            .record;
        RunStore::transition(&db, run.id, RunState::Validating).unwrap();
        RunStore::transition(&db, run.id, RunState::Queued).unwrap();
        RunStore::transition(&db, run.id, RunState::Provisioning).unwrap();
        RunStore::transition(&db, run.id, RunState::Running).unwrap();
        let run = RunStore::transition(&db, run.id, RunState::Interrupted).unwrap();
        assert!(
            !run.is_done,
            "interrupted is a crash marker, not completion"
        );
        let run = RunStore::transition(&db, run.id, RunState::RecoveryRequired).unwrap();
        assert!(run.is_done);
    }

    #[test]
    fn result_fields_persist_independently_of_status() {
        let db = db();
        let run = RunStore::create(&db, LbapId::generate(), LbapId::generate(), None)
            .expect("create")
            .record;
        RunStore::set_final_result(&db, run.id, "Booked the flight").expect("final");
        RunStore::set_structured_output(&db, run.id, &serde_json::json!({"flight": "AA100"}))
            .expect("structured");
        RunStore::set_usage(
            &db,
            run.id,
            &serde_json::json!({"input_tokens": 1200, "output_tokens": 80}),
        )
        .expect("usage");
        // Status unchanged and NOT done: results alone never imply completion.
        let row = RunStore::get(&db, run.id).expect("get").expect("exists");
        assert_eq!(row.run_status, RunState::Created);
        assert!(!row.is_done);
        assert_eq!(row.final_result.as_deref(), Some("Booked the flight"));
        assert_eq!(
            row.structured_output,
            Some(serde_json::json!({"flight": "AA100"}))
        );
        assert_eq!(
            row.usage,
            Some(serde_json::json!({"input_tokens": 1200, "output_tokens": 80}))
        );
        RunStore::set_is_successful(&db, run.id, Some(true)).expect("success");
        let row = RunStore::get(&db, run.id).expect("get").expect("exists");
        assert_eq!(row.is_successful, Some(true));
        // Judge verdict arrives later, on its own field (PSD §3.1 separate judge).
        RunStore::set_judgement(
            &db,
            run.id,
            &serde_json::json!({"verdict": "success", "model": "qwen3-local"}),
        )
        .expect("judgement");
        let row = RunStore::get(&db, run.id).expect("get").expect("exists");
        assert_eq!(
            row.judgement,
            Some(serde_json::json!({"verdict": "success", "model": "qwen3-local"}))
        );
        // Reset to "not judged" is legal (rerun judging).
        RunStore::set_is_successful(&db, run.id, None).expect("reset");
        assert_eq!(
            RunStore::get(&db, run.id).unwrap().unwrap().is_successful,
            None
        );
    }

    #[test]
    fn setters_fail_for_unknown_run() {
        let db = db();
        let ghost = LbapId::generate();
        assert!(RunStore::set_final_result(&db, ghost, "x").is_err());
        assert!(RunStore::set_judgement(&db, ghost, &serde_json::json!({})).is_err());
        assert!(RunStore::set_is_successful(&db, ghost, Some(false)).is_err());
        assert!(RunStore::transition(&db, ghost, RunState::Validating).is_err());
    }

    #[test]
    fn zdr_purge_removes_row_and_events() {
        let db = db();
        let run = RunStore::create(&db, LbapId::generate(), LbapId::generate(), Some("k1"))
            .expect("create")
            .record;
        EventStore::append_for_run(&db, run.id, EventKind::RunCreated, serde_json::json!({}))
            .expect("event");
        assert_eq!(RunStore::zdr_purge(&db, run.id).expect("purge"), 1);
        assert!(RunStore::get(&db, run.id).expect("get").is_none());
        assert!(EventStore::list_for_run(&db, run.id)
            .expect("list")
            .is_empty());
        // The idempotency key is gone too: the same key can create fresh.
        let again = RunStore::create(&db, run.project_id, run.session_id, Some("k1"))
            .expect("recreate after purge");
        assert!(again.created);
    }

    #[test]
    fn rows_survive_serde_roundtrip() {
        let db = db();
        let run = RunStore::create(&db, LbapId::generate(), LbapId::generate(), None)
            .expect("create")
            .record;
        let json = serde_json::to_string(&run).expect("serialize");
        let back: RunRow = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, run);
        // idempotency_key omitted when None (skip_serializing_if).
        assert!(!json.contains("idempotency_key"));
    }
}
