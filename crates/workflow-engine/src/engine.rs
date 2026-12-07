//! Versioned workflow definitions and the deterministic, approval-
//! gated executor (PSD §3.5 / M3-05, ADR-038).
//!
//! The definition is plain data: a name, steps with unique ids, each
//! step a `policy-security` ActionKind plus a JSON payload. The
//! executor walks the list, deciding each step with the SAME policy
//! engine and digest function the interactive approval flow uses — so
//! a workflow step and a hand-typed action are indistinguishable to
//! the approval layer. That is the whole point: workflows do not get
//! a second, weaker security path.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use policy_security::approvals::{action_digest, AgentAction, ApprovalPolicy, Decision};

/// One step of a workflow. `id` is stable within a version and is what
/// repair diffs and execution cursors refer to; `payload` is the exact
/// object the digest binds (same rules as interactive actions — money
/// is integer `amount_cents`, URLs are explicit).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepDef {
    pub id: String,
    pub kind: String,
    pub payload: Value,
    /// `stop` (default) halts the execution on failure at THIS step;
    /// `continue` marks the step failed but walks on. Only meaningful
    /// once real step execution exists (M3-06+); the planner already
    /// validates and records it.
    #[serde(default)]
    pub on_failure: OnFailure,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OnFailure {
    #[default]
    Stop,
    Continue,
}

/// A versioned workflow definition. `version` is assigned by the
/// storage layer (1-based, monotonic per name); the engine treats it
/// as opaque.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowDef {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub steps: Vec<StepDef>,
}

#[derive(Debug, thiserror::Error)]
pub enum WorkflowError {
    #[error("workflow definition invalid: {0}")]
    Invalid(String),
    #[error("unknown step id: {0}")]
    UnknownStep(String),
    #[error("execution is not awaiting approval (status {0})")]
    NotAwaitingApproval(String),
    #[error("approval digest {submitted} does not gate step '{step}' (expected {expected})")]
    DigestMismatch {
        step: String,
        expected: String,
        submitted: String,
    },
}

/// Validate a definition: non-empty name, at least one step, unique
/// step ids, known action kinds, object payloads, and every payload
/// digestable. Returns ALL problems, not just the first — repair
/// candidates deserve the full list.
pub fn validate(def: &WorkflowDef) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    let name = def.name.trim();
    if name.is_empty() {
        errors.push("name must be non-empty".to_string());
    }
    if name.len() > 128 {
        errors.push("name must be at most 128 characters".to_string());
    }
    if def.steps.is_empty() {
        errors.push("at least one step is required".to_string());
    }
    let mut seen = std::collections::BTreeSet::new();
    for (i, step) in def.steps.iter().enumerate() {
        let sid = step.id.trim();
        if sid.is_empty() {
            errors.push(format!("step {i}: id must be non-empty"));
        } else if !seen.insert(sid.to_string()) {
            errors.push(format!("step {i}: duplicate id '{sid}'"));
        }
        if policy_security::approvals::ActionKind::parse(&step.kind).is_none() {
            errors.push(format!(
                "step {i} ('{sid}'): kind must be navigate|form_submit|payment|download, got {:?}",
                step.kind
            ));
        }
        if !step.payload.is_object() {
            errors.push(format!("step {i} ('{sid}'): payload must be a JSON object"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// The digest a step will present to the approval layer — identical
/// function to interactive actions (ADR-037 binding, shared path).
pub fn step_digest(step: &StepDef) -> Result<String, WorkflowError> {
    let kind = policy_security::approvals::ActionKind::parse(&step.kind)
        .ok_or_else(|| WorkflowError::Invalid(format!("unknown kind {:?}", step.kind)))?;
    Ok(action_digest(kind, &step.payload))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "status")]
pub enum ExecutionStatus {
    /// All steps decided; the plan is fully approved-or-auto.
    Completed,
    /// Step `step` needs a human grant for digest `digest` before the
    /// walk continues.
    AwaitingApproval {
        step: String,
        digest: String,
        reasons: Vec<String>,
    },
    /// validate() refused the definition; nothing ran.
    Failed { errors: Vec<String> },
}

/// What happened to one step as the cursor passed it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepOutcome {
    pub step: String,
    pub digest: String,
    /// `auto` (policy allowed) or `approved` (a grant was consumed).
    pub via: String,
}

/// The full state of one execution walk — serializable, so the
/// storage layer can persist and resume it (the cursor IS the state).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionState {
    pub cursor: usize,
    pub status: ExecutionStatus,
    pub outcomes: Vec<StepOutcome>,
}

/// Deterministic walk over a validated definition.
pub struct WorkflowExecutor {
    pub(crate) def: WorkflowDef,
    pub(crate) policy: ApprovalPolicy,
}

impl WorkflowExecutor {
    pub fn new(def: WorkflowDef, policy: ApprovalPolicy) -> Self {
        Self { def, policy }
    }

    /// The definition being executed (read-only; steps + on_failure
    /// are what execution and repair inspect).
    pub fn def(&self) -> &WorkflowDef {
        &self.def
    }

    /// Start a fresh walk: validate, then decide steps until a gate
    /// stops the walk or the list is exhausted. A definition that
    /// fails validation yields `Failed` WITHOUT outcomes — nothing
    /// about an invalid plan runs.
    pub fn start(&self) -> ExecutionState {
        if let Err(errors) = validate(&self.def) {
            return ExecutionState {
                cursor: 0,
                status: ExecutionStatus::Failed { errors },
                outcomes: vec![],
            };
        }
        self.walk(0, vec![])
    }

    /// Resume a walk stopped at an approval gate. `granted_digest` is
    /// the digest of the grant the human made (M3-04 ApprovalStore);
    /// it must match the digest of the step that stopped the walk —
    /// presenting a grant for a DIFFERENT action is a digest mismatch,
    /// not a pass.
    pub fn resume(
        &self,
        state: &ExecutionState,
        granted_digest: &str,
    ) -> Result<ExecutionState, WorkflowError> {
        let (step, expected) = match &state.status {
            ExecutionStatus::AwaitingApproval { step, digest, .. } => {
                (step.clone(), digest.clone())
            }
            other => {
                return Err(WorkflowError::NotAwaitingApproval(format!("{other:?}")));
            }
        };
        if granted_digest != expected {
            return Err(WorkflowError::DigestMismatch {
                step,
                expected,
                submitted: granted_digest.to_string(),
            });
        }
        let mut outcomes = state.outcomes.clone();
        outcomes.push(StepOutcome {
            step,
            digest: expected,
            via: "approved".to_string(),
        });
        Ok(self.walk(state.cursor + 1, outcomes))
    }

    /// The walk: decide steps until one requires approval (stop, gate)
    /// or all are decided (complete). Never consults an LLM.
    fn walk(&self, from: usize, mut outcomes: Vec<StepOutcome>) -> ExecutionState {
        for (i, step) in self.def.steps.iter().enumerate().skip(from) {
            let action = AgentAction {
                kind: policy_security::approvals::ActionKind::parse(&step.kind)
                    .expect("validated kinds only"),
                payload: step.payload.clone(),
            };
            let digest = action.digest();
            match self.policy.decide(&action) {
                Decision::Auto => {
                    outcomes.push(StepOutcome {
                        step: step.id.clone(),
                        digest,
                        via: "auto".to_string(),
                    });
                }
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
            cursor: self.def.steps.len(),
            status: ExecutionStatus::Completed,
            outcomes,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn def(steps: serde_json::Value) -> WorkflowDef {
        serde_json::from_value(json!({
            "name": "acme-checkout",
            "steps": steps,
        }))
        .expect("def")
    }

    #[test]
    fn validation_reports_all_problems() {
        let bad = WorkflowDef {
            name: "  ".to_string(),
            description: String::new(),
            steps: vec![
                StepDef {
                    id: "s1".to_string(),
                    kind: "payment".to_string(),
                    payload: json!({"amount_cents": 100}),
                    on_failure: OnFailure::Stop,
                },
                StepDef {
                    id: "s1".to_string(),
                    kind: "transmogrify".to_string(),
                    payload: json!([1]),
                    on_failure: OnFailure::Stop,
                },
            ],
        };
        let errors = validate(&bad).expect_err("invalid");
        assert!(errors.iter().any(|e| e.contains("name")), "{errors:?}");
        assert!(
            errors.iter().any(|e| e.contains("duplicate id")),
            "{errors:?}"
        );
        assert!(
            errors.iter().any(|e| e.contains("transmogrify")),
            "{errors:?}"
        );
        assert!(
            errors
                .iter()
                .any(|e| e.contains("payload must be a JSON object")),
            "{errors:?}"
        );

        let good = def(json!([
            {"id": "open", "kind": "navigate", "payload": {"url": "https://acme.example/"}},
            {"id": "pay", "kind": "payment", "payload": {"amount_cents": 1999, "merchant": "ACME"}},
        ]));
        validate(&good).expect("valid");
    }

    #[test]
    fn step_digest_matches_interactive_binding() {
        let step = StepDef {
            id: "pay".to_string(),
            kind: "payment".to_string(),
            payload: json!({"amount_cents": 1999, "merchant": "ACME"}),
            on_failure: OnFailure::Stop,
        };
        let via_step = step_digest(&step).expect("digest");
        let via_action = action_digest(
            policy_security::approvals::ActionKind::Payment,
            &json!({"amount_cents": 1999, "merchant": "ACME"}),
        );
        assert_eq!(
            via_step, via_action,
            "workflow steps and interactive actions share one digest"
        );
    }

    #[test]
    fn gate_stops_the_walk_and_resume_consumes_the_right_grant() {
        let d = def(json!([
            {"id": "open", "kind": "navigate", "payload": {"url": "https://app.acme.example/login"}},
            {"id": "pay", "kind": "payment", "payload": {"amount_cents": 19999, "merchant": "ACME"}},
            {"id": "done", "kind": "navigate", "payload": {"url": "https://app.acme.example/receipt"}},
        ]));
        // Strict policy: no allow list, no payment threshold.
        let exec = WorkflowExecutor::new(d, ApprovalPolicy::default());

        // Even the FIRST step needs approval (empty allow list).
        let s0 = exec.start();
        let (sid, dig) = match &s0.status {
            ExecutionStatus::AwaitingApproval { step, digest, .. } => {
                (step.clone(), digest.clone())
            }
            other => panic!("expected gate, got {other:?}"),
        };
        assert_eq!(sid, "open");
        assert_eq!(s0.cursor, 0);

        // Presenting a grant for a DIFFERENT digest is a mismatch.
        let wrong = step_digest(&StepDef {
            id: "pay".to_string(),
            kind: "payment".to_string(),
            payload: json!({"amount_cents": 19999, "merchant": "ACME"}),
            on_failure: OnFailure::Stop,
        })
        .expect("digest");
        assert!(matches!(
            exec.resume(&s0, &wrong),
            Err(WorkflowError::DigestMismatch { .. })
        ));

        // The right grant advances to the NEXT gate.
        let s1 = exec.resume(&s0, &dig).expect("resume");
        let (sid2, dig2) = match &s1.status {
            ExecutionStatus::AwaitingApproval { step, digest, .. } => {
                (step.clone(), digest.clone())
            }
            other => panic!("expected gate 2, got {other:?}"),
        };
        assert_eq!(sid2, "pay");
        assert_eq!(s1.cursor, 1);
        assert_eq!(s1.outcomes.len(), 1);
        assert_eq!(s1.outcomes[0].via, "approved");

        // Completing the walk consumes every gate in order.
        let s2 = exec.resume(&s1, &dig2).expect("resume");
        let s3 = exec
            .resume(&s2, {
                match &s2.status {
                    ExecutionStatus::AwaitingApproval { digest, .. } => digest,
                    other => panic!("expected gate 3, got {other:?}"),
                }
            })
            .expect("resume");
        assert_eq!(s3.status, ExecutionStatus::Completed);
        assert_eq!(s3.cursor, 3);
        assert_eq!(s3.outcomes.len(), 3);
    }

    #[test]
    fn allow_listed_steps_run_auto_and_state_survives_a_roundtrip() {
        let d = def(json!([
            {"id": "open", "kind": "navigate", "payload": {"url": "https://app.acme.example/login"}},
            {"id": "fetch", "kind": "download", "payload": {"url": "https://cdn.acme.example/r.pdf"}},
        ]));
        let policy = ApprovalPolicy {
            allow_domains: vec!["acme.example".to_string()],
            ..Default::default()
        };
        let exec = WorkflowExecutor::new(d, policy);
        let state = exec.start();
        assert_eq!(state.status, ExecutionStatus::Completed);
        assert!(state.outcomes.iter().all(|o| o.via == "auto"));

        // The state serializes losslessly (storage persists it).
        let json = serde_json::to_string(&state).expect("serialize");
        let back: ExecutionState = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, state);

        // Resume on a completed state is refused, not misinterpreted.
        assert!(matches!(
            exec.resume(&state, "deadbeef"),
            Err(WorkflowError::NotAwaitingApproval(_))
        ));
    }

    #[test]
    fn invalid_definition_fails_without_outcomes() {
        let mut d = def(json!([
            {"id": "open", "kind": "navigate", "payload": {"url": "https://acme.example/"}},
        ]));
        d.steps[0].kind = "nope".to_string();
        let exec = WorkflowExecutor::new(d, ApprovalPolicy::default());
        let state = exec.start();
        match &state.status {
            ExecutionStatus::Failed { errors } => assert!(!errors.is_empty()),
            other => panic!("expected failed, got {other:?}"),
        }
        assert!(state.outcomes.is_empty(), "nothing ran");
        assert_eq!(state.cursor, 0);
    }
}
