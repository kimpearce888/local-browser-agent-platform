//! Versioned workflow persistence + execution rows (PSD §3.5 / M3-05,
//! ADR-038).
//!
//! Versions are IMMUTABLE: creating version n+1 is an INSERT; nothing
//! in this module ever UPDATEs a `definition_json`. The `(name,
//! version)` pair is unique, so a repaired definition can never
//! silently rewrite the version a schedule or an auditor pointed at.
//!
//! Execution rows persist the full `ExecutionState` JSON (cursor +
//! status + outcomes), so resume-after-approval is a pure load-walk-
//! save cycle — and the M3-04 approval gate does the stopping: the
//! executor parks the execution in `awaiting_approval` with the exact
//! digest a human must grant; `resume` refuses a grant whose digest
//! does not match the parked step (the mechanical enforcement point
//! promised in ADR-037).
//!
//! PITFALL (see memory): Db's mutex is NON-reentrant — every method
//! here completes its reads inside the SAME `with_conn` guard that did
//! the write; calling another store method inside the guard deadlocks.

use rusqlite::OptionalExtension;

use policy_security::approvals::ApprovalPolicy;
use workflow_engine::engine::WorkflowExecutor;
use workflow_engine::engine::{ExecutionState, ExecutionStatus, WorkflowError};

use crate::engine::{Db, StorageError};

fn storage_err(e: impl std::fmt::Display, what: &str) -> StorageError {
    StorageError::Invariant(format!("{what}: {e}"))
}

/// One immutable workflow version row.
#[derive(Debug, Clone, serde::Serialize)]
pub struct WorkflowRow {
    pub id: String,
    pub name: String,
    pub version: i64,
    pub definition_json: String,
    pub source_run_id: Option<String>,
    pub created_at: String,
}

/// One execution row — the persisted cursor over a version's steps.
#[derive(Debug, Clone, serde::Serialize)]
pub struct WorkflowExecutionRow {
    pub id: String,
    pub workflow_id: String,
    pub version: i64,
    pub run_id: String,
    pub status: String, // running|awaiting_approval|completed|failed
    pub cursor: i64,
    pub state_json: String,
    pub created_at: String,
    pub updated_at: String,
}

fn workflow_row_from(row: &rusqlite::Row<'_>) -> rusqlite::Result<WorkflowRow> {
    Ok(WorkflowRow {
        id: row.get("id")?,
        name: row.get("name")?,
        version: row.get("version")?,
        definition_json: row.get("definition_json")?,
        source_run_id: row.get("source_run_id")?,
        created_at: row.get("created_at")?,
    })
}

fn execution_row_from(row: &rusqlite::Row<'_>) -> rusqlite::Result<WorkflowExecutionRow> {
    Ok(WorkflowExecutionRow {
        id: row.get("id")?,
        workflow_id: row.get("workflow_id")?,
        version: row.get("version")?,
        run_id: row.get("run_id")?,
        status: row.get("status")?,
        cursor: row.get("cursor")?,
        state_json: row.get("state_json")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

pub struct WorkflowStore;

impl WorkflowStore {
    /// Create version 1 (or the next version) of a workflow. The
    /// definition MUST pass the engine validator first — invalid plans
    /// are never persisted.
    pub fn create_version(
        db: &Db,
        id: &str,
        definition: &workflow_engine::engine::WorkflowDef,
        source_run_id: Option<&str>,
    ) -> Result<WorkflowRow, StorageError> {
        workflow_engine::engine::validate(definition).map_err(|errors| {
            StorageError::Invariant(format!("invalid definition: {}", errors.join("; ")))
        })?;
        let now = chrono::Utc::now().to_rfc3339();
        let def_json = serde_json::to_string(definition)
            .map_err(|e| storage_err(e, "definition serialization"))?;
        db.with_conn(|conn| {
            // Next version for this NAME (versions are per-name).
            let next: i64 = conn
                .query_row(
                    "SELECT COALESCE(MAX(version), 0) + 1 FROM workflows WHERE name = ?1",
                    [&definition.name],
                    |r| r.get(0),
                )
                .map_err(|e| storage_err(e, "version query"))?;
            conn.execute(
                "INSERT INTO workflows (id, name, version, definition_json, source_run_id, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![id, definition.name, next, def_json, source_run_id, now],
            )
            .map_err(|e| storage_err(e, "workflow insert"))?;
            // Read back by (id, version): versions share the id, and
            // query_row would hand back the FIRST matching row.
            conn.query_row(
                "SELECT id, name, version, definition_json, source_run_id, created_at
                 FROM workflows WHERE id = ?1 AND version = ?2",
                rusqlite::params![id, next],
                workflow_row_from,
            )
            .optional()
            .map_err(|e| storage_err(e, "workflow readback"))?
            .ok_or_else(|| StorageError::Invariant("workflow row vanished".to_string()))
        })
    }

    pub fn get(db: &Db, id: &str) -> Result<Option<WorkflowRow>, StorageError> {
        db.with_conn(|conn| {
            conn.query_row(
                "SELECT id, name, version, definition_json, source_run_id, created_at
                 FROM workflows WHERE id = ?1",
                [id],
                workflow_row_from,
            )
            .optional()
            .map_err(|e| storage_err(e, "workflow get"))
        })
    }

    /// The row of (workflow, version); `None` for unknown pairs.
    pub fn get_version(
        db: &Db,
        id: &str,
        version: i64,
    ) -> Result<Option<WorkflowRow>, StorageError> {
        db.with_conn(|conn| {
            conn.query_row(
                "SELECT id, name, version, definition_json, source_run_id, created_at
                 FROM workflows WHERE id = ?1 AND version = ?2",
                rusqlite::params![id, version],
                workflow_row_from,
            )
            .optional()
            .map_err(|e| storage_err(e, "workflow get_version"))
        })
    }

    pub fn latest_version(db: &Db, id: &str) -> Result<Option<WorkflowRow>, StorageError> {
        db.with_conn(|conn| {
            conn.query_row(
                "SELECT id, name, version, definition_json, source_run_id, created_at
                 FROM workflows WHERE id = ?1 ORDER BY version DESC LIMIT 1",
                [id],
                workflow_row_from,
            )
            .optional()
            .map_err(|e| storage_err(e, "workflow latest"))
        })
    }

    pub fn list_versions(db: &Db, id: &str) -> Result<Vec<WorkflowRow>, StorageError> {
        db.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT id, name, version, definition_json, source_run_id, created_at
                     FROM workflows WHERE id = ?1 ORDER BY version",
                )
                .map_err(|e| storage_err(e, "workflow list prepare"))?;
            let rows = stmt
                .query_map([id], workflow_row_from)
                .map_err(|e| storage_err(e, "workflow list query"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| storage_err(e, "workflow list read"))?;
            Ok(rows)
        })
    }

    /// One row per workflow — its LATEST version — in TRUE creation order
    /// (M9-05: the collection list the UI page renders; version history
    /// stays on `list_versions`). The sort key is the workflow's FIRST
    /// version, so a repair (a new version) never reorders the list; the
    /// row's own created_at stays the latest version's.
    pub fn list(db: &Db) -> Result<Vec<WorkflowRow>, StorageError> {
        db.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT id, name, version, definition_json, source_run_id, created_at
                     FROM workflows
                     WHERE version = (SELECT MAX(version) FROM workflows w2 WHERE w2.id = workflows.id)
                     ORDER BY (SELECT MIN(created_at) FROM workflows w3 WHERE w3.id = workflows.id), id",
                )
                .map_err(|e| storage_err(e, "workflow list prepare"))?;
            let rows = stmt
                .query_map([], workflow_row_from)
                .map_err(|e| storage_err(e, "workflow list query"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| storage_err(e, "workflow list read"))?;
            Ok(rows)
        })
    }

    /// ZDR purge: workflow definitions of a run's provenance.
    pub fn purge_for_source_run(db: &Db, run_id: &str) -> Result<usize, StorageError> {
        db.with_conn(|conn| {
            conn.execute("DELETE FROM workflows WHERE source_run_id = ?1", [run_id])
                .map_err(|e| storage_err(e, "workflow purge"))
        })
    }
}

pub struct WorkflowExecutionStore;

impl WorkflowExecutionStore {
    /// Create an execution row from a fresh engine walk. The state the
    /// engine returned (running-gate or completed) is persisted as-is.
    pub fn create(
        db: &Db,
        id: &str,
        workflow_id: &str,
        version: i64,
        run_id: &str,
        def: &workflow_engine::engine::WorkflowDef,
        policy: &ApprovalPolicy,
    ) -> Result<WorkflowExecutionRow, StorageError> {
        let exec = WorkflowExecutor::new(def.clone(), policy.clone());
        let state = exec.start();
        Self::persist_state(db, id, workflow_id, version, run_id, &state, None)
    }

    /// (Re)write the execution row for a state. `existing_id` None =
    /// INSERT; Some = UPDATE (status/cursor/state/updated_at only —
    /// identity columns never move).
    fn persist_state(
        db: &Db,
        id: &str,
        workflow_id: &str,
        version: i64,
        run_id: &str,
        state: &ExecutionState,
        existing_id: Option<&str>,
    ) -> Result<WorkflowExecutionRow, StorageError> {
        let now = chrono::Utc::now().to_rfc3339();
        let status = match &state.status {
            ExecutionStatus::Completed => "completed",
            ExecutionStatus::AwaitingApproval { .. } => "awaiting_approval",
            ExecutionStatus::Failed { .. } => "failed",
        };
        let state_json =
            serde_json::to_string(state).map_err(|e| storage_err(e, "state serialization"))?;
        db.with_conn(|conn| {
            let n = match existing_id {
                Some(eid) => conn
                    .execute(
                        "UPDATE workflow_executions SET status = ?2, cursor = ?3, state_json = ?4,
                            updated_at = ?5 WHERE id = ?1",
                        rusqlite::params![eid, status, state.cursor as i64, state_json, now],
                    )
                    .map_err(|e| storage_err(e, "execution update"))?,
                None => conn
                    .execute(
                        "INSERT INTO workflow_executions (id, workflow_id, version, run_id,
                            status, cursor, state_json, created_at, updated_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
                        rusqlite::params![
                            id,
                            workflow_id,
                            version,
                            run_id,
                            status,
                            state.cursor as i64,
                            state_json,
                            now
                        ],
                    )
                    .map_err(|e| storage_err(e, "execution insert"))?,
            };
            if n != 1 {
                return Err(StorageError::Invariant(
                    "execution row write affected 0 rows".to_string(),
                ));
            }
            conn.query_row(
                "SELECT id, workflow_id, version, run_id, status, cursor, state_json,
                        created_at, updated_at
                 FROM workflow_executions WHERE id = ?1",
                [id],
                execution_row_from,
            )
            .optional()
            .map_err(|e| storage_err(e, "execution readback"))?
            .ok_or_else(|| StorageError::Invariant("execution row vanished".to_string()))
        })
    }

    pub fn get(db: &Db, id: &str) -> Result<Option<WorkflowExecutionRow>, StorageError> {
        db.with_conn(|conn| {
            conn.query_row(
                "SELECT id, workflow_id, version, run_id, status, cursor, state_json,
                        created_at, updated_at
                 FROM workflow_executions WHERE id = ?1",
                [id],
                execution_row_from,
            )
            .optional()
            .map_err(|e| storage_err(e, "execution get"))
        })
    }

    /// Persist a NEW ExecutionState for an existing execution row —
    /// the executed walk (M3-07, ADR-040) replaces the decision-only
    /// state; status and cursor follow the state.
    pub fn save_state(
        db: &Db,
        exec_id: &str,
        state: &ExecutionState,
    ) -> Result<WorkflowExecutionRow, StorageError> {
        let now = chrono::Utc::now().to_rfc3339();
        let status = match &state.status {
            ExecutionStatus::Completed => "completed",
            ExecutionStatus::AwaitingApproval { .. } => "awaiting_approval",
            ExecutionStatus::Failed { .. } => "failed",
        };
        let state_json =
            serde_json::to_string(state).map_err(|e| storage_err(e, "state serialization"))?;
        db.with_conn(|conn| {
            let n = conn
                .execute(
                    "UPDATE workflow_executions SET status = ?2, cursor = ?3, state_json = ?4,
                        updated_at = ?5 WHERE id = ?1",
                    rusqlite::params![exec_id, status, state.cursor as i64, state_json, now],
                )
                .map_err(|e| storage_err(e, "execution save_state"))?;
            if n != 1 {
                return Err(StorageError::Invariant(format!(
                    "execution '{exec_id}' not found for save_state"
                )));
            }
            conn.query_row(
                "SELECT id, workflow_id, version, run_id, status, cursor, state_json,
                        created_at, updated_at
                 FROM workflow_executions WHERE id = ?1",
                [exec_id],
                execution_row_from,
            )
            .optional()
            .map_err(|e| storage_err(e, "execution save_state readback"))?
            .ok_or_else(|| StorageError::Invariant("execution row vanished".to_string()))
        })
    }

    pub fn list_for_workflow(
        db: &Db,
        workflow_id: &str,
    ) -> Result<Vec<WorkflowExecutionRow>, StorageError> {
        db.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT id, workflow_id, version, run_id, status, cursor, state_json,
                            created_at, updated_at
                     FROM workflow_executions WHERE workflow_id = ?1 ORDER BY created_at, id",
                )
                .map_err(|e| storage_err(e, "execution list prepare"))?;
            let rows = stmt
                .query_map([workflow_id], execution_row_from)
                .map_err(|e| storage_err(e, "execution list query"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| storage_err(e, "execution list read"))?;
            Ok(rows)
        })
    }

    /// The most recent executions across ALL workflows (newest first).
    /// The Studio Workflows tab renders this global view; the per-
    /// workflow list above stays the SDK contract (`?workflowId=`).
    pub fn list_recent(db: &Db, limit: i64) -> Result<Vec<WorkflowExecutionRow>, StorageError> {
        db.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT id, workflow_id, version, run_id, status, cursor, state_json,
                            created_at, updated_at
                     FROM workflow_executions ORDER BY created_at DESC, id DESC LIMIT ?1",
                )
                .map_err(|e| storage_err(e, "execution recent prepare"))?;
            let rows = stmt
                .query_map([limit], execution_row_from)
                .map_err(|e| storage_err(e, "execution recent query"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| storage_err(e, "execution recent read"))?;
            Ok(rows)
        })
    }

    /// THE M3-04 GATE, mechanically enforced. Resumes a parked
    /// execution: loads the state, requires the row to be in
    /// `awaiting_approval`, requires the presented grant digest to
    /// match the parked step's digest (a grant for a different action
    /// is a mismatch, never a pass), then continues the walk and
    /// persists the new state. The approval row itself was already
    /// consumed atomically by the approvals API before this is called.
    pub fn resume(
        db: &Db,
        execution_id: &str,
        granted_digest: &str,
        policy: &ApprovalPolicy,
    ) -> Result<WorkflowExecutionRow, WorkflowError> {
        let row = Self::get(db, execution_id)
            .map_err(|e| WorkflowError::Invalid(format!("execution load: {e}")))?
            .ok_or_else(|| WorkflowError::UnknownStep(execution_id.to_string()))?;
        if row.status != "awaiting_approval" {
            return Err(WorkflowError::NotAwaitingApproval(row.status.clone()));
        }
        let state: ExecutionState = serde_json::from_str(&row.state_json)
            .map_err(|e| WorkflowError::Invalid(format!("state deserialization: {e}")))?;
        let def = Self::definition_for(db, &row.workflow_id, row.version)
            .map_err(|e| WorkflowError::Invalid(format!("definition load: {e}")))?;
        let exec = WorkflowExecutor::new(def, policy.clone());
        let next = exec.resume(&state, granted_digest)?;
        let updated = Self::persist_state(
            db,
            execution_id,
            &row.workflow_id,
            row.version,
            &row.run_id,
            &next,
            Some(execution_id),
        )
        .map_err(|e| WorkflowError::Invalid(format!("execution persist: {e}")))?;
        Ok(updated)
    }

    fn definition_for(
        db: &Db,
        workflow_id: &str,
        version: i64,
    ) -> Result<workflow_engine::engine::WorkflowDef, StorageError> {
        let row = WorkflowStore::get_version(db, workflow_id, version)?
            .ok_or_else(|| StorageError::Invariant("workflow version missing".to_string()))?;
        serde_json::from_str(&row.definition_json)
            .map_err(|e| storage_err(e, "definition deserialization"))
    }

    pub fn purge_for_run(db: &Db, run_id: &str) -> Result<usize, StorageError> {
        db.with_conn(|conn| {
            conn.execute(
                "DELETE FROM workflow_executions WHERE run_id = ?1",
                [run_id],
            )
            .map_err(|e| storage_err(e, "execution purge"))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn db() -> Db {
        Db::open_in_memory().expect("db")
    }

    fn def_with(name: &str, steps: serde_json::Value) -> workflow_engine::engine::WorkflowDef {
        serde_json::from_value(json!({"name": name, "steps": steps})).expect("def")
    }

    #[test]
    fn versions_are_immutable_and_monotonic_per_name() {
        let db = db();
        let v1 = def_with(
            "checkout",
            json!([{"id": "open", "kind": "navigate", "payload": {"url": "https://acme.example/"}}]),
        );
        let r1 = WorkflowStore::create_version(&db, "wf-1", &v1, Some("run-1")).expect("v1");
        assert_eq!(r1.version, 1);
        // A "repair" = version 2 with a changed payload.
        let v2 = def_with(
            "checkout",
            json!([{"id": "open", "kind": "navigate", "payload": {"url": "https://acme.example/v2/"}}]),
        );
        let r2 = WorkflowStore::create_version(&db, "wf-1", &v2, None).expect("v2");
        assert_eq!(r2.version, 2);
        // v1's definition is untouched.
        let r1b = WorkflowStore::get_version(&db, "wf-1", 1)
            .expect("v1")
            .expect("row");
        assert_eq!(
            r1b.definition_json, r1.definition_json,
            "version 1 immutable"
        );
        // Versions of ANOTHER name start at 1.
        let other = def_with(
            "refunds",
            json!([{"id": "open", "kind": "navigate", "payload": {"url": "https://acme.example/r"}}]),
        );
        let ro = WorkflowStore::create_version(&db, "wf-2", &other, None).expect("other");
        assert_eq!(ro.version, 1);
        assert_eq!(
            WorkflowStore::list_versions(&db, "wf-1")
                .expect("versions")
                .len(),
            2
        );
    }

    #[test]
    fn invalid_definitions_never_persist() {
        let db = db();
        let bad = def_with(
            "broken",
            json!([{"id": "dup", "kind": "payment", "payload": {}},
                   {"id": "dup", "kind": "payment", "payload": {}}]),
        );
        let err = WorkflowStore::create_version(&db, "wf-bad", &bad, None).expect_err("refused");
        assert!(err.to_string().contains("invalid definition"), "{err}");
        assert!(WorkflowStore::get(&db, "wf-bad").expect("get").is_none());
    }

    #[test]
    fn execution_parks_at_the_gate_and_resume_enforces_the_digest() {
        let db = db();
        let def = def_with(
            "checkout",
            json!([
                {"id": "open", "kind": "navigate", "payload": {"url": "https://app.acme.example/"}},
                {"id": "pay", "kind": "payment", "payload": {"amount_cents": 19999, "merchant": "ACME", "url": "https://pay.acme.example/checkout"}},
            ]),
        );
        let wf = WorkflowStore::create_version(&db, "wf-gate", &def, None).expect("wf");
        // Strict policy: everything needs approval.
        let policy = ApprovalPolicy::default();
        let ex = WorkflowExecutionStore::create(
            &db, "wx-1", "wf-gate", wf.version, "run-g", &def, &policy,
        )
        .expect("execution");
        assert_eq!(ex.status, "awaiting_approval");
        assert_eq!(ex.cursor, 0);
        let state: ExecutionState = serde_json::from_str(&ex.state_json).expect("state");
        let parked_digest = match &state.status {
            ExecutionStatus::AwaitingApproval { digest, .. } => digest.clone(),
            other => panic!("expected gate, got {other:?}"),
        };

        // Resume with the WRONG digest is refused and persists nothing.
        let wrong = "0".repeat(64);
        assert!(matches!(
            WorkflowExecutionStore::resume(&db, "wx-1", &wrong, &policy),
            Err(WorkflowError::DigestMismatch { .. })
        ));
        assert_eq!(
            WorkflowExecutionStore::get(&db, "wx-1")
                .expect("get")
                .expect("row")
                .status,
            "awaiting_approval"
        );

        // The right digest walks on to the next gate.
        let next =
            WorkflowExecutionStore::resume(&db, "wx-1", &parked_digest, &policy).expect("resume");
        assert_eq!(next.status, "awaiting_approval");
        assert_eq!(next.cursor, 1);
        // Resume on a non-parked row is refused: a permissive policy
        // COMPLETES the walk, and resume on a completed row refuses.
        let permissive = ApprovalPolicy {
            allow_domains: vec!["acme.example".to_string()],
            max_auto_payment_cents: Some(1_000_000),
            ..Default::default()
        };
        let done = WorkflowExecutionStore::create(
            &db,
            "wx-2",
            "wf-gate",
            wf.version,
            "run-g",
            &def,
            &permissive,
        )
        .expect("execution 2");
        assert_eq!(done.status, "completed");
        assert!(matches!(
            WorkflowExecutionStore::resume(&db, &done.id, &parked_digest, &permissive),
            Err(WorkflowError::NotAwaitingApproval(_))
        ));
    }

    #[test]
    fn purge_for_run_removes_executions() {
        let db = db();
        let def = def_with(
            "w",
            json!([{"id": "s", "kind": "navigate", "payload": {"url": "https://acme.example/"}}]),
        );
        let policy = ApprovalPolicy::default();
        WorkflowExecutionStore::create(&db, "wx-p1", "wf-x", 1, "run-p", &def, &policy)
            .expect("ex");
        WorkflowExecutionStore::create(&db, "wx-p2", "wf-x", 1, "run-p", &def, &policy)
            .expect("ex");
        assert_eq!(
            WorkflowExecutionStore::purge_for_run(&db, "run-p").expect("purge"),
            2
        );
        assert!(WorkflowExecutionStore::get(&db, "wx-p1")
            .expect("get")
            .is_none());
    }

    #[test]
    fn list_returns_latest_version_of_every_workflow_in_creation_order() {
        let db = db();
        let alpha_v1 = def_with(
            "alpha",
            json!([{"id": "s", "kind": "navigate", "payload": {"url": "https://a.example/"}}]),
        );
        let a1 = WorkflowStore::create_version(&db, "wf-a", &alpha_v1, None).expect("alpha v1");
        let beta = def_with(
            "beta",
            json!([{"id": "s", "kind": "download", "payload": {"url": "https://b.example/"}}]),
        );
        let b1 = WorkflowStore::create_version(&db, "wf-b", &beta, None).expect("beta v1");
        // A repair of "alpha": SAME id, SAME name → version 2.
        let alpha_v2 = def_with(
            "alpha",
            json!([{"id": "s", "kind": "navigate", "payload": {"url": "https://a.example/v2/"}}]),
        );
        let a2 = WorkflowStore::create_version(&db, "wf-a", &alpha_v2, None).expect("alpha v2");
        assert_eq!(a2.version, a1.version + 1);

        let rows = WorkflowStore::list(&db).expect("list");
        // ONE row per workflow (both alpha versions collapse to the latest),
        // creation order with the id as the deterministic tie-break.
        assert_eq!(rows.len(), 2, "one row per workflow, not per version");
        assert_eq!(rows[0].id, "wf-a");
        assert_eq!(rows[0].version, a2.version, "the LATEST version");
        assert!(
            rows[0].definition_json.contains("/v2/"),
            "latest definition wins"
        );
        assert_eq!(rows[1].id, "wf-b");
        assert_eq!(rows[1].version, b1.version);
    }
}
