//! `PgRunStore` — the PostgreSQL twin of `storage::runs::RunStore`
//! (ADR-041). Every method mirrors the SQLite semantics exactly:
//! create-or-get via the unique (project_id, idempotency_key) index,
//! graph-checked transitions through `core_domain::RunState`,
//! independent result setters (never collapsing status), and the ZDR
//! purge that deletes row + events before `VACUUM`.

use crate::{pg_err, PgStore};
use core_domain::{LbapId, RunState};
use storage::runs::{Created, RunRow};
use storage::StorageError;

fn parse_id(s: &str, what: &str) -> Result<LbapId, StorageError> {
    LbapId::parse(s).map_err(|e| StorageError::Invariant(format!("{what}: {e}")))
}

fn row_to_run(row: &tokio_postgres::Row) -> Result<RunRow, StorageError> {
    let id: String = row.try_get(0).map_err(pg_err)?;
    let project: String = row.try_get(1).map_err(pg_err)?;
    let session: String = row.try_get(2).map_err(pg_err)?;
    let idempotency_key: Option<String> = row.try_get(3).map_err(pg_err)?;
    let status: String = row.try_get(4).map_err(pg_err)?;
    let is_done: i64 = row.try_get(5).map_err(pg_err)?;
    let is_successful: Option<i64> = row.try_get(6).map_err(pg_err)?;
    let judgement: Option<String> = row.try_get(7).map_err(pg_err)?;
    let final_result: Option<String> = row.try_get(8).map_err(pg_err)?;
    let structured_output: Option<String> = row.try_get(9).map_err(pg_err)?;
    let usage: Option<String> = row.try_get(10).map_err(pg_err)?;
    let model: Option<String> = row.try_get(11).map_err(pg_err)?;
    let task: Option<String> = row.try_get(12).map_err(pg_err)?;
    let _skills_raw: Option<String> = row.try_get(13).map_err(pg_err)?;
    let created_at: String = row.try_get(14).map_err(pg_err)?;

    let state = status
        .parse::<RunState>()
        .map_err(|e| StorageError::Invariant(format!("run_status {status:?}: {e}")))?;
    let json = |s: Option<String>, what: &str| -> Result<Option<serde_json::Value>, StorageError> {
        s.map(|raw| {
            serde_json::from_str(&raw)
                .map_err(|e| StorageError::Invariant(format!("{what} json: {e}")))
        })
        .transpose()
    };
    Ok(RunRow {
        id: parse_id(&id, "run id")?,
        project_id: parse_id(&project, "project id")?,
        session_id: parse_id(&session, "session id")?,
        idempotency_key,
        run_status: state,
        is_done: is_done != 0,
        is_successful: is_successful.map(|v| v != 0),
        judgement: json(judgement, "judgement")?,
        final_result,
        structured_output: json(structured_output, "structured_output")?,
        usage: json(usage, "usage")?,
        model,
        task,
        created_at,
        updated_at: row.try_get(15).map_err(pg_err)?,
    })
}

const COLUMN_SELECT: &str = "SELECT id, project_id, session_id, idempotency_key, run_status, \
     is_done, is_successful, judgement, final_result, structured_output, usage, \
     model, task, skills, created_at, updated_at \
     FROM runs";

/// Namespace mirroring `storage::runs::RunStore` (associated fns on a
/// unit struct, exactly like the SQLite store).
pub struct PgRunStore;

impl PgRunStore {
    /// Atomic create-or-get. When `idempotency_key` is set and a row
    /// already exists for (project, key), the EXISTING row is returned
    /// with `created: false` — the same contract as the SQLite store.
    pub fn create(
        db: &PgStore,
        project_id: LbapId,
        session_id: LbapId,
        idempotency_key: Option<&str>,
    ) -> Result<Created<RunRow>, StorageError> {
        let run_id = LbapId::generate();
        let project = project_id.to_string();
        let session = session_id.to_string();
        let key = idempotency_key.map(|s| s.to_string());
        let now = chrono::Utc::now().to_rfc3339();
        let id = run_id.to_string();
        let inserted = db.with_client(move |c| {
            Box::pin(async move {
                // ON CONFLICT DO NOTHING replicates INSERT OR IGNORE.
                let n = c
                    .execute(
                        "INSERT INTO runs
                             (id, project_id, session_id, idempotency_key,
                              run_status, is_done, created_at, updated_at)
                         VALUES ($1, $2, $3, $4, 'created', 0, $5, $5)
                         ON CONFLICT (project_id, idempotency_key) DO NOTHING",
                        &[&id, &project, &session, &key, &now],
                    )
                    .await
                    .map_err(pg_err)?;
                Ok(n == 1)
            })
        })?;
        if inserted {
            let row = Self::get(db, run_id)?.expect("just-inserted row must exist");
            Ok(Created {
                record: row,
                created: true,
            })
        } else {
            // Fetch the pre-existing row for this (project, key) pair.
            let existing = Self::get_by_idempotency(db, project_id, idempotency_key)?;
            match existing {
                Some(row) => Ok(Created {
                    record: row,
                    created: false,
                }),
                None => Err(StorageError::Invariant(
                    "ON CONFLICT ignored but no existing row matched — corrupt unique index"
                        .to_string(),
                )),
            }
        }
    }

    fn get_by_idempotency(
        db: &PgStore,
        project: LbapId,
        idempotency_key: Option<&str>,
    ) -> Result<Option<RunRow>, StorageError> {
        let project = project.to_string();
        let key = idempotency_key.map(|s| s.to_string());
        db.with_client(move |c| {
            Box::pin(async move {
                let rows = c
                    .query(
                        &format!("{COLUMN_SELECT} WHERE project_id = $1 AND idempotency_key = $2"),
                        &[&project, &key],
                    )
                    .await
                    .map_err(pg_err)?;
                rows.first().map(row_to_run).transpose()
            })
        })
    }

    /// Fetch one run by id.
    pub fn get(db: &PgStore, run_id: LbapId) -> Result<Option<RunRow>, StorageError> {
        let id = run_id.to_string();
        db.with_client(move |c| {
            Box::pin(async move {
                let rows = c
                    .query(&format!("{COLUMN_SELECT} WHERE id = $1"), &[&id])
                    .await
                    .map_err(pg_err)?;
                rows.first().map(row_to_run).transpose()
            })
        })
    }

    /// List runs, newest first, `limit` clamped 1..=500 (same contract
    /// as the SQLite store).
    pub fn list(
        db: &PgStore,
        project: Option<&LbapId>,
        limit: u32,
    ) -> Result<Vec<RunRow>, StorageError> {
        let limit = i64::from(limit.clamp(1, 500));
        let project = project.map(|p| p.to_string());
        db.with_client(move |c| {
            Box::pin(async move {
                let rows = match &project {
                    Some(p) => c
                        .query(
                            &format!(
                                "{COLUMN_SELECT} WHERE project_id = $1 \
                                 ORDER BY created_at DESC LIMIT $2"
                            ),
                            &[p, &limit],
                        )
                        .await
                        .map_err(pg_err)?,
                    None => c
                        .query(
                            &format!("{COLUMN_SELECT} ORDER BY created_at DESC LIMIT $1"),
                            &[&limit],
                        )
                        .await
                        .map_err(pg_err)?,
                };
                rows.iter().map(row_to_run).collect()
            })
        })
    }

    /// Advance a run's status through the legal graph; sets `is_done`
    /// for terminal states and stamps `updated_at`. The graph check
    /// runs in-process against `core_domain::RunState::transition`
    /// BEFORE any SQL — identical to the SQLite store.
    pub fn transition(
        db: &PgStore,
        run_id: LbapId,
        next: RunState,
    ) -> Result<RunRow, StorageError> {
        let row = Self::get(db, run_id)?
            .ok_or_else(|| StorageError::Invariant(format!("run {run_id} not found")))?;
        let mut state = row.run_status;
        state
            .transition(next)
            .map_err(|e| StorageError::Invariant(e.to_string()))?;
        let is_done = i64::from(state.is_terminal());
        let status = state.to_string();
        let now = chrono::Utc::now().to_rfc3339();
        let id = run_id.to_string();
        db.with_client(move |c| {
            Box::pin(async move {
                c.execute(
                    "UPDATE runs SET run_status = $1, is_done = $2, updated_at = $3 WHERE id = $4",
                    &[&status, &is_done, &now, &id],
                )
                .await
                .map_err(pg_err)?;
                Ok(())
            })
        })?;
        Ok(Self::get(db, run_id)?.expect("row just updated"))
    }

    /// Column setter shared by the independent result setters and the
    /// v4 metadata setters — the fixed call-site allowlist mirrors the
    /// SQLite store's `set_column` (no user-controlled identifiers).
    fn set_column(
        db: &PgStore,
        run_id: LbapId,
        column: &'static str,
        value: Option<String>,
    ) -> Result<(), StorageError> {
        let now = chrono::Utc::now().to_rfc3339();
        let id = run_id.to_string();
        // Column names come only from the fixed call sites below —
        // never user input — so the identifier interpolation here is
        // safe (same reasoning as the SQLite store).
        let sql = format!("UPDATE runs SET {column} = $1, updated_at = $2 WHERE id = $3");
        db.with_client(move |c| {
            Box::pin(async move {
                let affected = c
                    .execute(&sql, &[&value, &now, &id])
                    .await
                    .map_err(pg_err)?;
                if affected == 0 {
                    return Err(StorageError::Invariant(format!("run {id} not found")));
                }
                Ok(())
            })
        })
    }

    /// Record the requested model id (v4 `RunSummary.model`).
    pub fn set_model(db: &PgStore, run_id: LbapId, model: &str) -> Result<(), StorageError> {
        Self::set_column(db, run_id, "model", Some(model.to_string()))
    }

    /// Record the task text (v4 `RunSummary.task`).
    pub fn set_task(db: &PgStore, run_id: LbapId, task: &str) -> Result<(), StorageError> {
        Self::set_column(db, run_id, "task", Some(task.to_string()))
    }

    /// Record the skill names (M3-06 provenance) as a JSON array.
    pub fn set_skills(db: &PgStore, run_id: LbapId, names: &[String]) -> Result<(), StorageError> {
        let json = serde_json::to_string(&names.to_vec())
            .map_err(|e| StorageError::Invariant(format!("skills json: {e}")))?;
        Self::set_column(db, run_id, "skills", Some(json))
    }

    /// Read the skill names back from the dedicated column (RunRow
    /// does not carry them — same shape as the SQLite store, whose
    /// `skills()` also queries the column directly).
    pub fn skills(db: &PgStore, run_id: LbapId) -> Result<Option<Vec<String>>, StorageError> {
        let id = run_id.to_string();
        db.with_client(move |c| {
            Box::pin(async move {
                let row = c
                    .query_opt("SELECT skills FROM runs WHERE id = $1", &[&id])
                    .await
                    .map_err(pg_err)?;
                match row
                    .and_then(|r| r.try_get::<_, Option<String>>(0).ok())
                    .flatten()
                {
                    None => Ok(None),
                    Some(raw) => serde_json::from_str::<Vec<String>>(&raw)
                        .map(Some)
                        .map_err(|e| StorageError::Invariant(format!("skills json: {e}"))),
                }
            })
        })
    }

    /// Set the final result text (PSD §4 separated field).
    pub fn set_final_result(
        db: &PgStore,
        run_id: LbapId,
        value: Option<&str>,
    ) -> Result<(), StorageError> {
        Self::set_column(db, run_id, "final_result", value.map(|s| s.to_string()))
    }

    /// Set the structured output JSON (PSD §4 separated field).
    pub fn set_structured_output(
        db: &PgStore,
        run_id: LbapId,
        value: Option<serde_json::Value>,
    ) -> Result<(), StorageError> {
        let raw = value
            .map(|v| serde_json::to_string(&v))
            .transpose()
            .map_err(|e| StorageError::Invariant(format!("structured_output: {e}")))?;
        Self::set_column(db, run_id, "structured_output", raw)
    }

    /// Set the judge verdict JSON (PSD §4 separated field).
    pub fn set_judgement(
        db: &PgStore,
        run_id: LbapId,
        value: Option<serde_json::Value>,
    ) -> Result<(), StorageError> {
        let raw = value
            .map(|v| serde_json::to_string(&v))
            .transpose()
            .map_err(|e| StorageError::Invariant(format!("judgement: {e}")))?;
        Self::set_column(db, run_id, "judgement", raw)
    }

    /// Set the usage JSON (PSD §4 separated field).
    pub fn set_usage(
        db: &PgStore,
        run_id: LbapId,
        value: Option<serde_json::Value>,
    ) -> Result<(), StorageError> {
        let raw = value
            .map(|v| serde_json::to_string(&v))
            .transpose()
            .map_err(|e| StorageError::Invariant(format!("usage: {e}")))?;
        Self::set_column(db, run_id, "usage", raw)
    }

    /// Set the task-success flag. This NEVER collapses into the status
    /// graph (PSD §4): `is_successful` is an independent nullable
    /// column and stays None until the judge rules.
    pub fn set_is_successful(
        db: &PgStore,
        run_id: LbapId,
        value: Option<bool>,
    ) -> Result<(), StorageError> {
        let v = value.map(i64::from);
        let now = chrono::Utc::now().to_rfc3339();
        let id = run_id.to_string();
        db.with_client(move |c| {
            Box::pin(async move {
                let affected = c
                    .execute(
                        "UPDATE runs SET is_successful = $1, updated_at = $2 WHERE id = $3",
                        &[&v, &now, &id],
                    )
                    .await
                    .map_err(pg_err)?;
                if affected == 0 {
                    return Err(StorageError::Invariant(format!("run {id} not found")));
                }
                Ok(())
            })
        })
    }

    /// ZDR purge (PSD §3.4): delete the run's events, then the run
    /// row, then `VACUUM ANALYZE` so dead tuples are not recoverable.
    /// Returns the number of run rows deleted (0 or 1).
    pub fn zdr_purge(db: &PgStore, run_id: LbapId) -> Result<usize, StorageError> {
        let id = run_id.to_string();
        db.with_client(move |c| {
            Box::pin(async move {
                c.execute("DELETE FROM run_events WHERE run_id = $1", &[&id])
                    .await
                    .map_err(pg_err)?;
                let deleted = c
                    .execute("DELETE FROM runs WHERE id = $1", &[&id])
                    .await
                    .map_err(pg_err)?;
                // One VACUUM per simple-query message (see
                // PgStore::zdr_maintenance — a multi-statement batch is
                // one implicit transaction and VACUUM refuses it).
                c.batch_execute("VACUUM ANALYZE runs;")
                    .await
                    .map_err(pg_err)?;
                c.batch_execute("VACUUM ANALYZE run_events;")
                    .await
                    .map_err(pg_err)?;
                Ok(deleted as usize)
            })
        })
    }
}
