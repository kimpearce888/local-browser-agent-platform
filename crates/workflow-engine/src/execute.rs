//! Step execution with real on_failure semantics (PSD §3.5 / M3-07,
//! ADR-040): the M3-05 executor DECIDED steps; this module RUNS the
//! decided ones.
//!
//! Rules, all deterministic, no LLM:
//! - a step whose policy decision is `Auto` is handed to the
//!   `StepRunner`; its result decides the outcome — `auto-executed`
//!   on success, `failed` on error;
//! - a step that was approved (grant consumed) RUNS too, and its
//!   outcome is `approved-executed` / `failed` — approval grants the
//!   right to attempt, not a guarantee of success;
//! - `on_failure: stop` (default) halts the walk at the failing step:
//!   status `Failed { errors: [one entry] }`, cursor pinned to the
//!   failed step, and the failure message preserved VERBATIM;
//! - `on_failure: continue` records the failed outcome and walks on
//!   to completion;
//! - an approval gate parks exactly as in M3-05 — execution never
//!   bypasses the policy engine, and outcome digests stay the SAME
//!   digests the grant was bound to.

use serde_json::Value;

use policy_security::approvals::Decision;

use crate::engine::{
    ExecutionState, ExecutionStatus, OnFailure, StepDef, StepOutcome, WorkflowError,
    WorkflowExecutor,
};

/// What actually executes a step. The engine stays pure: tests inject
/// deterministic runners; the API layer wires the host-worker runner.
pub trait StepRunner {
    fn run(&self, step: &StepDef) -> Result<Value, String>;
}

/// A runner that always fails with the given message — the honest
/// default when no host worker is configured.
pub struct UnavailableRunner {
    pub reason: String,
}

impl StepRunner for UnavailableRunner {
    fn run(&self, _step: &StepDef) -> Result<Value, String> {
        Err(self.reason.clone())
    }
}

impl WorkflowExecutor {
    /// Full EXECUTED walk from the first step: every auto-decided
    /// step runs through `runner`, approval gates park exactly as in
    /// the M3-05 decision walk. A fresh walk, NOT a continuation —
    /// `start()` decides but never executes, so its cursor/outcomes
    /// must not be trusted here.
    pub fn execute(&self, runner: &dyn StepRunner) -> ExecutionState {
        self.walk_executed(0, vec![], runner)
    }

    /// Resume after a GRANT from the PARKED state: execute the
    /// approved step itself, then the rest of the walk with `runner`.
    /// (The parked cursor is trusted here — it IS the gate.)
    pub fn resume_executed(
        &self,
        state: &ExecutionState,
        granted_digest: &str,
        runner: &dyn StepRunner,
    ) -> Result<ExecutionState, WorkflowError> {
        let (step_id, expected) = match &state.status {
            ExecutionStatus::AwaitingApproval { step, digest, .. } => {
                (step.clone(), digest.clone())
            }
            other => return Err(WorkflowError::NotAwaitingApproval(format!("{other:?}"))),
        };
        if granted_digest != expected {
            return Err(WorkflowError::DigestMismatch {
                step: step_id.clone(),
                expected,
                submitted: granted_digest.to_string(),
            });
        }
        // The approved step RUNS now — the grant bound its digest.
        let step = self
            .def()
            .steps
            .iter()
            .find(|s| s.id == step_id)
            .ok_or_else(|| WorkflowError::UnknownStep(step_id.clone()))?;
        let mut outcomes = state.outcomes.clone();
        match runner.run(step) {
            Ok(_) => outcomes.push(StepOutcome {
                step: step_id,
                digest: expected,
                via: "approved-executed".to_string(),
            }),
            Err(err) => {
                outcomes.push(StepOutcome {
                    step: step_id.clone(),
                    digest: expected,
                    via: "failed".to_string(),
                });
                if step.on_failure == OnFailure::Stop {
                    return Ok(ExecutionState {
                        cursor: state.cursor,
                        status: ExecutionStatus::Failed {
                            errors: vec![format!("step '{}': {}", step_id, err)],
                        },
                        outcomes,
                    });
                }
                return Ok(self.walk_executed(state.cursor + 1, outcomes, runner));
            }
        }
        Ok(self.walk_executed(state.cursor + 1, outcomes, runner))
    }

    fn walk_executed(
        &self,
        from: usize,
        mut outcomes: Vec<StepOutcome>,
        runner: &dyn StepRunner,
    ) -> ExecutionState {
        for (i, step) in self.def().steps.iter().enumerate().skip(from) {
            let action = policy_security::approvals::AgentAction {
                kind: policy_security::approvals::ActionKind::parse(&step.kind)
                    .expect("validated kinds only"),
                payload: step.payload.clone(),
            };
            let digest = action.digest();
            match self.policy.decide(&action) {
                Decision::Auto => match runner.run(step) {
                    Ok(_) => outcomes.push(StepOutcome {
                        step: step.id.clone(),
                        digest,
                        via: "auto-executed".to_string(),
                    }),
                    Err(err) => {
                        outcomes.push(StepOutcome {
                            step: step.id.clone(),
                            digest,
                            via: "failed".to_string(),
                        });
                        if step.on_failure == OnFailure::Stop {
                            return ExecutionState {
                                cursor: i,
                                status: ExecutionStatus::Failed {
                                    errors: vec![format!("step '{}': {}", step.id, err)],
                                },
                                outcomes,
                            };
                        }
                    }
                },
                Decision::RequiresApproval { reasons } => {
                    return ExecutionState {
                        cursor: i,
                        status: ExecutionStatus::AwaitingApproval {
                            step: step.id.clone(),
                            digest,
                            reasons,
                        },
                        outcomes,
                    };
                }
            }
        }
        ExecutionState {
            cursor: self.def().steps.len(),
            status: ExecutionStatus::Completed,
            outcomes,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{validate, WorkflowDef};
    use policy_security::approvals::ApprovalPolicy;
    use serde_json::json;
    use std::collections::BTreeMap;

    /// Deterministic fake: succeeds for whitelisted step ids, fails
    /// with a fixed message otherwise, counting invocations.
    struct FakeRunner {
        ok: Vec<&'static str>,
        error: String,
        calls: std::sync::Mutex<Vec<String>>,
    }

    impl FakeRunner {
        fn new(ok: Vec<&'static str>, error: &str) -> Self {
            Self {
                ok,
                error: error.to_string(),
                calls: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    impl StepRunner for FakeRunner {
        fn run(&self, step: &StepDef) -> Result<Value, String> {
            self.calls.lock().expect("lock").push(step.id.clone());
            if self.ok.contains(&step.id.as_str()) {
                Ok(json!({ "step": step.id, "done": true }))
            } else {
                Err(self.error.clone())
            }
        }
    }

    fn executor(steps: serde_json::Value) -> WorkflowExecutor {
        let def: WorkflowDef = serde_json::from_value(json!({
            "name": "acme-checkout",
            "steps": steps,
        }))
        .expect("def");
        validate(&def).expect("valid");
        // Strict default policy, but with the test hosts allowed so
        // navigation auto-decides (payment still gates: no threshold).
        let policy = ApprovalPolicy {
            allow_domains: vec!["a.example".to_string(), "b.example".to_string()],
            ..ApprovalPolicy::default()
        };
        WorkflowExecutor::new(def, policy)
    }

    #[test]
    fn stop_halts_at_the_failing_step_with_verbatim_error_and_pin_cursor() {
        let ex = executor(json!([
            {"id": "open", "kind": "navigate", "payload": {"url": "https://a.example"}},
            {"id": "pay", "kind": "navigate", "payload": {"url": "https://b.example/pay"}},
            {"id": "after", "kind": "navigate", "payload": {"url": "https://b.example/after"}},
        ]));
        let runner = FakeRunner::new(vec!["open"], "host worker unavailable: socket missing");
        let done = ex.execute(&runner);
        match &done.status {
            ExecutionStatus::Failed { errors } => {
                assert_eq!(errors.len(), 1, "{errors:?}");
                assert!(
                    errors[0].contains("step 'pay': host worker unavailable: socket missing"),
                    "{errors:?}"
                );
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        assert_eq!(done.cursor, 1, "cursor pinned to the failed step");
        // 'after' never ran.
        assert!(!done.outcomes.iter().any(|o| o.step == "after"));
        assert_eq!(
            runner.calls.lock().expect("lock").as_slice(),
            ["open", "pay"],
            "executed exactly the steps it reached"
        );
    }

    #[test]
    fn continue_records_failure_and_walks_to_completion() {
        let ex = executor(json!([
            {"id": "open", "kind": "navigate", "payload": {"url": "https://a.example"},
             "on_failure": "continue"},
            {"id": "grab", "kind": "download", "payload": {"url": "https://b.example/f"}},
        ]));
        let runner = FakeRunner::new(vec!["grab"], "flaky navigation");
        let done = ex.execute(&runner);
        assert_eq!(done.status, ExecutionStatus::Completed, "{:?}", done.status);
        let open = done
            .outcomes
            .iter()
            .find(|o| o.step == "open")
            .expect("open");
        assert_eq!(open.via, "failed");
        let grab = done
            .outcomes
            .iter()
            .find(|o| o.step == "grab")
            .expect("grab");
        assert_eq!(grab.via, "auto-executed");
    }

    #[test]
    fn success_path_marks_auto_executed_and_keeps_digests() {
        let ex = executor(json!([
            {"id": "open", "kind": "navigate", "payload": {"url": "https://a.example"}},
            {"id": "grab", "kind": "download", "payload": {"url": "https://a.example/f"}},
        ]));
        let runner = FakeRunner::new(vec!["open", "grab"], "unused");
        let done = ex.execute(&runner);
        assert_eq!(done.status, ExecutionStatus::Completed);
        for o in &done.outcomes {
            assert_eq!(o.via, "auto-executed");
            assert_eq!(
                o.digest,
                step_digest_of(&ex, &o.step),
                "digest is the grant-bound one"
            );
        }
    }

    fn step_digest_of(ex: &WorkflowExecutor, id: &str) -> String {
        let def = ex.def();
        let step = def.steps.iter().find(|s| s.id == id).expect("step");
        crate::engine::step_digest(step).expect("digest")
    }

    #[test]
    fn approval_gate_parks_even_with_a_runner() {
        // payment requires approval under the default policy.
        let ex = executor(json!([
            {"id": "open", "kind": "navigate", "payload": {"url": "https://a.example"}},
            {"id": "pay", "kind": "payment", "payload": {"amount_cents": 100}},
        ]));
        let runner = FakeRunner::new(vec!["open"], "unused");
        let done = ex.execute(&runner);
        match &done.status {
            ExecutionStatus::AwaitingApproval { step, .. } => assert_eq!(step, "pay"),
            other => panic!("expected gate, got {other:?}"),
        }
        assert_eq!(done.cursor, 1);
    }

    #[test]
    fn resume_executes_the_approved_step_then_walks() {
        let ex = executor(json!([
            {"id": "open", "kind": "navigate", "payload": {"url": "https://a.example"}},
            {"id": "pay", "kind": "payment", "payload": {"amount_cents": 100}},
            {"id": "grab", "kind": "download", "payload": {"url": "https://a.example/f"}},
        ]));
        let runner = FakeRunner::new(vec!["open", "pay", "grab"], "unused");
        let parked = ex.execute(&runner);
        let digest = match &parked.status {
            ExecutionStatus::AwaitingApproval { digest, .. } => digest.clone(),
            other => panic!("expected gate, got {other:?}"),
        };
        let done = ex
            .resume_executed(&parked, &digest, &runner)
            .expect("resume");
        assert_eq!(done.status, ExecutionStatus::Completed);
        let pay = done.outcomes.iter().find(|o| o.step == "pay").expect("pay");
        assert_eq!(pay.via, "approved-executed", "{}", pay.via);
        let grab = done
            .outcomes
            .iter()
            .find(|o| o.step == "grab")
            .expect("grab");
        assert_eq!(grab.via, "auto-executed");
        // Exactly one execution per step.
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for c in runner.calls.lock().expect("lock").iter() {
            *counts.entry(c.clone()).or_default() += 1;
        }
        assert_eq!(counts.get("pay"), Some(&1));
        assert_eq!(counts.get("grab"), Some(&1));
    }

    #[test]
    fn approved_step_failing_respects_that_steps_on_failure() {
        let ex = executor(json!([
            {"id": "pay", "kind": "payment", "payload": {"amount_cents": 100}},
        ]));
        let runner = FakeRunner::new(vec![], "gateway timeout");
        let parked = ex.execute(&runner);
        let digest = match &parked.status {
            ExecutionStatus::AwaitingApproval { digest, .. } => digest.clone(),
            other => panic!("expected gate, got {other:?}"),
        };
        let done = ex
            .resume_executed(&parked, &digest, &runner)
            .expect("resume ok");
        match &done.status {
            ExecutionStatus::Failed { errors } => assert!(
                errors[0].contains("step 'pay': gateway timeout"),
                "{errors:?}"
            ),
            other => panic!("expected Failed, got {other:?}"),
        }
        // The failed outcome carries the grant-bound digest.
        let pay = done.outcomes.iter().find(|o| o.step == "pay").expect("pay");
        assert_eq!(pay.via, "failed");
        assert_eq!(pay.digest, digest);
    }

    #[test]
    fn wrong_digest_still_refused_by_resume_executed() {
        let ex = executor(json!([
            {"id": "pay", "kind": "payment", "payload": {"amount_cents": 100}},
        ]));
        let runner = FakeRunner::new(vec!["pay"], "unused");
        let parked = ex.execute(&runner);
        let err = ex
            .resume_executed(&parked, "deadbeef", &runner)
            .expect_err("digest mismatch");
        assert!(err.to_string().contains("digest"), "{err}");
        // And the step never ran.
        assert!(runner.calls.lock().expect("lock").is_empty());
    }

    #[test]
    fn resume_executed_on_non_awaiting_state_refused() {
        let ex = executor(json!([
            {"id": "open", "kind": "navigate", "payload": {"url": "https://a.example"}},
        ]));
        let runner = FakeRunner::new(vec!["open"], "unused");
        let done = ex.execute(&runner);
        let err = ex
            .resume_executed(&done, "whatever", &runner)
            .expect_err("not awaiting");
        assert!(err.to_string().contains("not awaiting approval"), "{err}");
    }

    #[test]
    fn execution_is_deterministic_for_the_same_runner() {
        let ex = executor(json!([
            {"id": "a", "kind": "navigate", "payload": {"url": "https://a.example"}},
            {"id": "b", "kind": "navigate", "payload": {"url": "https://b.example"}},
        ]));
        let run = || {
            let runner = FakeRunner::new(vec![], "err");
            ex.execute(&runner)
        };
        let r1 = run();
        let r2 = run();
        assert_eq!(r1, r2, "same runner behavior -> same state");
        assert_eq!(
            r1.status,
            ExecutionStatus::Failed {
                errors: vec!["step 'a': err".to_string()]
            }
        );
    }
}
