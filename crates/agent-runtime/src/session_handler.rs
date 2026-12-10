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

/// M7-06 (ADR-061): a process-wide hook the API layer installs at
/// serve setup — run-terminal events fan out to the signed webhook
/// pipeline. The runtime itself stays db-only (no state dependency).
pub type EventHook = Arc<dyn Fn(&str, serde_json::Value) + Send + Sync>;

static EVENT_HOOK: std::sync::OnceLock<EventHook> = std::sync::OnceLock::new();

/// Install the fan-out hook (called once from the api-server setup).
pub fn set_event_hook(hook: EventHook) {
    let _ = EVENT_HOOK.set(hook);
}

fn dispatch_event(event: &str, data: serde_json::Value) {
    if let Some(hook) = EVENT_HOOK.get() {
        hook(event, data);
    }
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
        append_state_event(&self.db, run_id, from, to)
    }

    fn append_kind_event(
        &self,
        run_id: LbapId,
        kind: EventKind,
        payload: Value,
    ) -> Result<(), String> {
        append_kind_event(&self.db, run_id, kind, payload)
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
        // M10-03: the in-run human-handoff tool. `requested` moves the
        // run into `awaiting_human` (the browser reaper pauses on that
        // state — the session's timeout is PAUSED while a human is
        // deciding); `resumed` returns it to `running` before the turn's
        // terminal verdict. Idempotent: a stale resume is a no-op, and a
        // request on a non-running run keeps the event but skips the
        // transition (the terminal state absorbs it).
        match event.get("type").and_then(Value::as_str) {
            Some("human_handoff_requested") => {
                let row = RunStore::get(&self.db, run_id)
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!("run {run_id} not found"))?;
                if row.run_status == RunState::Running
                    && row.run_status.can_transition_to(RunState::AwaitingHuman)
                {
                    RunStore::transition(&self.db, run_id, RunState::AwaitingHuman)
                        .map_err(|e| e.to_string())?;
                    let envelope = EventStore::append_for_run(
                        &self.db,
                        run_id,
                        EventKind::RunStateChanged,
                        json!({
                            "to": "awaiting_human",
                            "reason": event.get("reason").cloned().unwrap_or(Value::Null),
                        }),
                    )
                    .map_err(|e| e.to_string())?;
                    return u64::try_from(envelope.sequence).map_err(|e| e.to_string());
                }
            }
            Some("human_handoff_resumed") => {
                if let Ok(Some(row)) = RunStore::get(&self.db, run_id) {
                    if row.run_status == RunState::AwaitingHuman {
                        RunStore::transition(&self.db, run_id, RunState::Running)
                            .map_err(|e| e.to_string())?;
                        let envelope = EventStore::append_for_run(
                            &self.db,
                            run_id,
                            EventKind::RunStateChanged,
                            json!({ "to": "running", "reason": "handoff resumed" }),
                        )
                        .map_err(|e| e.to_string())?;
                        return u64::try_from(envelope.sequence).map_err(|e| e.to_string());
                    }
                }
                // Not awaiting: a stale resume (cancel/finish raced the
                // timeout) — the event still lands in the ledger.
            }
            _ => {}
        }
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
        judgement: Option<&Value>,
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
        // M7-06: the terminal event fans out to the webhook pipeline.
        dispatch_event(
            match terminal {
                RunState::Completed => "run.completed",
                RunState::Failed => "run.failed",
                RunState::TimedOut => "run.timed_out",
                _ => "run.cancelled",
            },
            json!({
                "runId": run_id.to_string(),
                "from": row.run_status.to_string(),
                "to": terminal.to_string(),
            }),
        );
        if let Some(result) = final_result {
            RunStore::set_final_result(&self.db, run_id, result).map_err(|e| e.to_string())?;
        }
        if let Some(usage) = usage {
            RunStore::set_usage(&self.db, run_id, usage).map_err(|e| e.to_string())?;
        }
        if let Some(judgement) = judgement {
            RunStore::set_judgement(&self.db, run_id, judgement).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

/// Shared: append a run-state-change event (M7-01 ADR-057 — both the
/// creating handler and the pinned handler evolve the SAME graph).
fn append_state_event(db: &Db, run_id: LbapId, from: RunState, to: RunState) -> Result<(), String> {
    EventStore::append_for_run(
        db,
        run_id,
        EventKind::RunStateChanged,
        json!({ "from": from.to_string(), "to": to.to_string() }),
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// Shared: append one kinded run event.
fn append_kind_event(
    db: &Db,
    run_id: LbapId,
    kind: EventKind,
    payload: Value,
) -> Result<(), String> {
    EventStore::append_for_run(db, run_id, kind, payload)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Shared: queued -> provisioning -> running for a turn.
fn begin_turn(db: &Db, run_id: LbapId, prompt: &str) -> Result<(), String> {
    let row = RunStore::get(db, run_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("run {run_id} not found"))?;
    match row.run_status {
        RunState::Queued => {
            RunStore::transition(db, run_id, RunState::Provisioning).map_err(|e| e.to_string())?;
            append_state_event(db, run_id, RunState::Queued, RunState::Provisioning)?;
            RunStore::transition(db, run_id, RunState::Running).map_err(|e| e.to_string())?;
            append_state_event(db, run_id, RunState::Provisioning, RunState::Running)?;
        }
        // Multi-turn runs (sequential `add_new_task`): already running.
        RunState::Running => {}
        other => {
            return Err(format!(
                "run {run_id} is {other}; a turn requires queued or running"
            ))
        }
    }
    append_kind_event(
        db,
        run_id,
        EventKind::LlmTurnStarted,
        json!({ "prompt_chars": prompt.chars().count() }),
    )
}

/// Shared: append one worker output item; returns the durable sequence.
fn append_output(db: &Db, run_id: LbapId, event: &Value) -> Result<u64, String> {
    let envelope = EventStore::append_for_run(db, run_id, EventKind::RunOutputItem, event.clone())
        .map_err(|e| e.to_string())?;
    u64::try_from(envelope.sequence).map_err(|e| e.to_string())
}

/// Shared: terminal transition + result/usage persistence. Tolerant of
/// the run ALREADY being in the requested terminal state (the v4 cancel
/// route may have transitioned first — M7-01 ADR-057).
fn finish_run(
    db: &Db,
    run_id: LbapId,
    outcome: &str,
    final_result: Option<&str>,
    usage: Option<&Value>,
    judgement: Option<&Value>,
) -> Result<(), String> {
    let terminal = match outcome {
        crate::ipc_server::OUTCOME_COMPLETED => RunState::Completed,
        crate::ipc_server::OUTCOME_FAILED => RunState::Failed,
        crate::ipc_server::OUTCOME_TIMED_OUT => RunState::TimedOut,
        crate::ipc_server::OUTCOME_CANCELLED => RunState::Cancelled,
        other => return Err(format!("unknown outcome {other:?}")),
    };
    let row = RunStore::get(db, run_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("run {run_id} not found"))?;
    if row.run_status == terminal {
        return Ok(());
    }
    RunStore::transition(db, run_id, terminal).map_err(|e| e.to_string())?;
    let kind = match terminal {
        RunState::Completed => EventKind::RunCompleted,
        RunState::Failed => EventKind::RunFailed,
        _ => EventKind::RunStateChanged,
    };
    append_kind_event(
        db,
        run_id,
        kind,
        json!({ "from": row.run_status.to_string(), "to": terminal.to_string() }),
    )?;
    if let Some(result) = final_result {
        RunStore::set_final_result(db, run_id, result).map_err(|e| e.to_string())?;
    }
    if let Some(usage) = usage {
        RunStore::set_usage(db, run_id, usage).map_err(|e| e.to_string())?;
    }
    if let Some(judgement) = judgement {
        RunStore::set_judgement(db, run_id, judgement).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// A `SessionHandler` pinned to the run row the API ALREADY created
/// (M7-01 ADR-057): `run_start` returns the pinned id instead of
/// inserting a second row; turn/event/done share the exact state graph
/// of `StorageSessionHandler` via the free functions above.
pub struct PinnedRunHandler {
    db: Arc<Db>,
    run_id: String,
}

impl PinnedRunHandler {
    #[must_use]
    pub fn new(db: Arc<Db>, run_id: String) -> Self {
        Self { db, run_id }
    }

    fn parse_run(run_id: &str) -> Result<LbapId, String> {
        LbapId::parse(run_id).map_err(|e| format!("invalid run_id {run_id:?}: {e}"))
    }
}

impl SessionHandler for PinnedRunHandler {
    fn run_start(&mut self, task: &str, idempotency_key: Option<&str>) -> Result<String, String> {
        // The run row EXISTS (the API created it); nothing to insert. A
        // fresh `created` row still needs the legal warm-up walk the
        // creating handler does (created -> validating -> queued).
        let run_id = Self::parse_run(&self.run_id)?;
        let row = RunStore::get(&self.db, run_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("run {run_id} not found"))?;
        if row.run_status == RunState::Created {
            RunStore::transition(&self.db, run_id, RunState::Validating)
                .map_err(|e| e.to_string())?;
            append_kind_event(
                &self.db,
                run_id,
                EventKind::RunCreated,
                json!({ "task": task, "idempotency_key": idempotency_key, "via": "api-drive" }),
            )?;
            append_state_event(&self.db, run_id, RunState::Created, RunState::Validating)?;
            RunStore::transition(&self.db, run_id, RunState::Queued).map_err(|e| e.to_string())?;
            append_state_event(&self.db, run_id, RunState::Validating, RunState::Queued)?;
        }
        Ok(self.run_id.clone())
    }

    fn run_turn(&mut self, run_id: &str, prompt: &str) -> Result<(), String> {
        begin_turn(&self.db, Self::parse_run(run_id)?, prompt)
    }

    fn run_event(&mut self, run_id: &str, event: &Value) -> Result<u64, String> {
        append_output(&self.db, Self::parse_run(run_id)?, event)
    }

    fn run_done(
        &mut self,
        run_id: &str,
        outcome: &str,
        final_result: Option<&str>,
        usage: Option<&Value>,
        judgement: Option<&Value>,
    ) -> Result<(), String> {
        finish_run(
            &self.db,
            Self::parse_run(run_id)?,
            outcome,
            final_result,
            usage,
            judgement,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc_server::{OUTCOME_COMPLETED, OUTCOME_FAILED};
    use storage::migrations;

    fn test_db() -> std::sync::Arc<Db> {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("test.sqlite")).expect("open");
        migrations::apply(&db).expect("migrate");
        std::mem::forget(dir); // the db outlives the guard on purpose
        std::sync::Arc::new(db)
    }

    #[test]
    fn pinned_handler_drives_the_api_created_run_row() {
        let db = test_db();
        let project = LbapId::generate();
        let session = LbapId::generate();
        // The API creates the row FIRST (create_run, status queued).
        let created = RunStore::create(&db, project, session, None).expect("create");
        let run_id = created.record.id.to_string();
        assert_eq!(RunStore::list(&db, None, 100).expect("list").len(), 1);

        let mut handler = PinnedRunHandler::new(std::sync::Arc::clone(&db), run_id.clone());
        // run_start returns the PINNED id and inserts NOTHING.
        let started = handler.run_start("fixture task", None).expect("start");
        assert_eq!(started, run_id, "pinned id, not a new row");
        assert_eq!(RunStore::list(&db, None, 100).expect("list").len(), 1);

        handler.run_turn(&run_id, "turn one").expect("turn");
        let row = RunStore::get(&db, LbapId::parse(&run_id).expect("id"))
            .expect("get")
            .expect("row");
        assert_eq!(row.run_status, RunState::Running, "queued -> .. -> running");

        let seq = handler
            .run_event(&run_id, &serde_json::json!({"step": "navigate"}))
            .expect("event");
        assert!(seq >= 1, "durable sequence");

        handler
            .run_done(
                &run_id,
                OUTCOME_COMPLETED,
                Some("{\"ok\": true}"),
                Some(&serde_json::json!({"inputTokens": 3})),
                Some(&serde_json::json!({"is_successful": true, "is_done": true})),
            )
            .expect("done");
        let row = RunStore::get(&db, LbapId::parse(&run_id).expect("id"))
            .expect("get")
            .expect("row");
        assert_eq!(row.run_status, RunState::Completed);
        assert_eq!(row.final_result.as_deref(), Some("{\"ok\": true}"));
        assert!(row.usage.is_some(), "usage persisted");
        assert!(
            row.judgement
                .as_ref()
                .and_then(|j| j.get("is_successful"))
                .is_some(),
            "judgement persisted: {:?}",
            row.judgement
        );

        // Idempotent same-terminal done (the v4 cancel raced us).
        handler
            .run_done(&run_id, OUTCOME_COMPLETED, None, None, None)
            .expect("idempotent terminal");

        // A DIFFERENT terminal after completion is still illegal.
        assert!(handler
            .run_done(&run_id, OUTCOME_FAILED, None, None, None)
            .is_err());

        // Events: state graph + output + completion all durable.
        let events =
            EventStore::list_for_run(&db, LbapId::parse(&run_id).expect("id")).expect("events");
        assert!(
            events.len() >= 4,
            "turn + output + terminal events: {}",
            events.len()
        );
    }
}
