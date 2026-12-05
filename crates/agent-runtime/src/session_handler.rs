//! The supervisor's durable session handler: every worker request lands in
//! the storage engine (ADR-011/ADR-012) through the legal `RunState` graph
//! (PSD §4). Invariant preserved: result setters (`final_result`, `usage`,
//! `is_successful`, …) NEVER touch `run_status` — status moves only through
//! `RunStore::transition`.

use std::sync::Arc;

use core_domain::{EventKind, LbapId, RunState};
use serde_json::{json, Value};
use storage::engine::Db;
use storage::events::EventStore;
use storage::runs::RunStore;

use crate::ipc_server::{
    SessionHandler, OUTCOME_CANCELLED, OUTCOME_COMPLETED, OUTCOME_FAILED, OUTCOME_TIMED_OUT,
};

/// Durable writes for one session's worker connection.
pub struct StorageSessionHandler {
    db: Arc<Db>,
    project_id: LbapId,
    session_id: LbapId,
}

impl StorageSessionHandler {
    pub fn new(db: Arc<Db>, project_id: LbapId, session_id: LbapId) -> Self {
        Self {
            db,
            project_id,
            session_id,
        }
    }

    fn append_state_event(
        &self,
        run_id: LbapId,
        from: RunState,
        to: RunState,
    ) -> Result<(), String> {
        EventStore::append_for_run(
            &self.db,
            run_id,
            EventKind::RunStateChanged,
            json!({ "from": from.to_string(), "to": to.to_string() }),
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    fn append_kind_event(
        &self,
        run_id: LbapId,
        kind: EventKind,
        payload: Value,
    ) -> Result<(), String> {
        EventStore::append_for_run(&self.db, run_id, kind, payload)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    fn parse_run(run_id: &str) -> Result<LbapId, String> {
        LbapId::parse(run_id).map_err(|e| format!("invalid run_id {run_id:?}: {e}"))
    }
}

impl SessionHandler for StorageSessionHandler {
    fn run_start(&mut self, task: &str, idempotency_key: Option<&str>) -> Result<String, String> {
        let outcome = RunStore::create(&self.db, self.project_id, self.session_id, idempotency_key)
            .map_err(|e| e.to_string())?;
        let run_id = outcome.record.id;
        if outcome.created {
            // Legal graph: created -> validating -> queued.
            RunStore::transition(&self.db, run_id, RunState::Validating)
                .map_err(|e| e.to_string())?;
            self.append_kind_event(
                run_id,
                EventKind::RunCreated,
                json!({ "task": task, "idempotency_key": idempotency_key }),
            )?;
            self.append_state_event(run_id, RunState::Created, RunState::Validating)?;
            RunStore::transition(&self.db, run_id, RunState::Queued).map_err(|e| e.to_string())?;
            self.append_state_event(run_id, RunState::Validating, RunState::Queued)?;
        }
        Ok(run_id.to_string())
    }

    fn run_turn(&mut self, run_id: &str, prompt: &str) -> Result<(), String> {
        let run_id = Self::parse_run(run_id)?;
        let row = RunStore::get(&self.db, run_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("run {run_id} not found"))?;
        match row.run_status {
            RunState::Queued => {
                // queued -> provisioning -> running (legal two-hop).
                RunStore::transition(&self.db, run_id, RunState::Provisioning)
                    .map_err(|e| e.to_string())?;
                self.append_state_event(run_id, RunState::Queued, RunState::Provisioning)?;
                RunStore::transition(&self.db, run_id, RunState::Running)
                    .map_err(|e| e.to_string())?;
                self.append_state_event(run_id, RunState::Provisioning, RunState::Running)?;
            }
            // Multi-turn runs (sequential `add_new_task`): already running.
            RunState::Running => {}
            other => {
                return Err(format!(
                    "run {run_id} is {other}; a turn requires queued or running"
                ))
            }
        }
        self.append_kind_event(
            run_id,
            EventKind::LlmTurnStarted,
            json!({ "prompt_chars": prompt.chars().count() }),
        )
    }

    fn run_event(&mut self, run_id: &str, event: &Value) -> Result<u64, String> {
        let run_id = Self::parse_run(run_id)?;
        let envelope =
            EventStore::append_for_run(&self.db, run_id, EventKind::RunOutputItem, event.clone())
                .map_err(|e| e.to_string())?;
        u64::try_from(envelope.sequence).map_err(|e| e.to_string())
    }

    fn run_done(
        &mut self,
        run_id: &str,
        outcome: &str,
        final_result: Option<&str>,
        usage: Option<&Value>,
    ) -> Result<(), String> {
        let run_id = Self::parse_run(run_id)?;
        let terminal = match outcome {
            OUTCOME_COMPLETED => RunState::Completed,
            OUTCOME_FAILED => RunState::Failed,
            OUTCOME_TIMED_OUT => RunState::TimedOut,
            OUTCOME_CANCELLED => RunState::Cancelled,
            other => return Err(format!("unknown outcome {other:?}")),
        };
        let row = RunStore::get(&self.db, run_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("run {run_id} not found"))?;
        RunStore::transition(&self.db, run_id, terminal).map_err(|e| e.to_string())?;
        let kind = match terminal {
            RunState::Completed => EventKind::RunCompleted,
            RunState::Failed => EventKind::RunFailed,
            _ => EventKind::RunStateChanged,
        };
        self.append_kind_event(
            run_id,
            kind,
            json!({ "from": row.run_status.to_string(), "to": terminal.to_string() }),
        )?;
        if let Some(result) = final_result {
            RunStore::set_final_result(&self.db, run_id, result).map_err(|e| e.to_string())?;
        }
        if let Some(usage) = usage {
            RunStore::set_usage(&self.db, run_id, usage).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}
