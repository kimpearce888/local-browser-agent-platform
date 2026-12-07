//! AI-assisted repair with a deterministic test gate (PSD §3.5 / M3-05,
//! ADR-038).
//!
//! The LLM proposes a candidate definition; it NEVER writes a version.
//! The candidate passes through `repair_gate`: schema validation (same
//! `validate` as execution) plus a step-by-step digest diff against the
//! base version. The report tells the human exactly what the repair
//! would change — added/removed/changed steps by id and digest — and
//! whether the candidate is acceptable. Storage turns an ACCEPTED gate
//! into version n+1 (an INSERT; old versions stay untouched).

use crate::engine::{validate, StepDef, WorkflowDef, WorkflowError};
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StepDiff {
    pub step: String,
    pub kind: ChangeKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_digest: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Added,
    Removed,
    Changed,
    Unchanged,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepairGateReport {
    /// Definition-level validation errors (empty = schema OK).
    pub errors: Vec<String>,
    /// Per-step digest diff vs the base version, in candidate order.
    pub diff: Vec<StepDiff>,
    /// true iff the candidate is schema-valid (the gate PASSES and a
    /// version may be created). A no-op repair (zero changes) is valid
    /// but flagged in `noop`.
    pub acceptable: bool,
    pub noop: bool,
}

fn digest_of(step: &StepDef) -> String {
    crate::engine::step_digest(step).unwrap_or_else(|_| "<invalid>".to_string())
}

/// Diff the candidate against the base and validate it. The gate is
/// pure: same inputs, same report — the AI is auditable after the fact.
pub fn repair_gate(base: &WorkflowDef, candidate: &WorkflowDef) -> RepairGateReport {
    let errors = match validate(candidate) {
        Ok(()) => vec![],
        Err(errors) => errors,
    };
    let acceptable = errors.is_empty();

    let base_by_id: std::collections::BTreeMap<&str, &StepDef> =
        base.steps.iter().map(|s| (s.id.as_str(), s)).collect();

    let mut diff = Vec::new();
    let mut changes = 0usize;
    for step in &candidate.steps {
        match base_by_id.get(step.id.as_str()) {
            None => {
                changes += 1;
                diff.push(StepDiff {
                    step: step.id.clone(),
                    kind: ChangeKind::Added,
                    old_digest: None,
                    new_digest: Some(digest_of(step)),
                });
            }
            Some(old) => {
                let (old_d, new_d) = (digest_of(old), digest_of(step));
                let kind = if old_d == new_d && old.on_failure == step.on_failure {
                    ChangeKind::Unchanged
                } else {
                    changes += 1;
                    ChangeKind::Changed
                };
                diff.push(StepDiff {
                    step: step.id.clone(),
                    kind,
                    old_digest: Some(old_d),
                    new_digest: Some(new_d),
                });
            }
        }
    }
    for (id, old) in &base_by_id {
        if !candidate.steps.iter().any(|s| s.id == *id) {
            changes += 1;
            diff.push(StepDiff {
                step: (*id).to_string(),
                kind: ChangeKind::Removed,
                old_digest: Some(digest_of(old)),
                new_digest: None,
            });
        }
    }

    RepairGateReport {
        errors,
        diff,
        acceptable,
        noop: acceptable && changes == 0,
    }
}

/// Convenience for the API layer: map a gate failure to the engine
/// error type so callers have one error vocabulary.
pub fn require_acceptable(
    base: &WorkflowDef,
    candidate: &WorkflowDef,
) -> Result<RepairGateReport, WorkflowError> {
    let report = repair_gate(base, candidate);
    if report.acceptable {
        Ok(report)
    } else {
        Err(WorkflowError::Invalid(report.errors.join("; ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn base() -> WorkflowDef {
        serde_json::from_value(json!({
            "name": "acme-checkout",
            "steps": [
                {"id": "open", "kind": "navigate", "payload": {"url": "https://app.acme.example/"}},
                {"id": "pay", "kind": "payment", "payload": {"amount_cents": 1999, "merchant": "ACME"}},
            ],
        }))
        .expect("base")
    }

    #[test]
    fn noop_and_identical_repairs_pass_without_changes() {
        let b = base();
        let report = repair_gate(&b, &b);
        assert!(report.acceptable);
        assert!(report.noop);
        assert!(report.diff.iter().all(|d| d.kind == ChangeKind::Unchanged));
    }

    #[test]
    fn amount_fix_is_visible_as_a_changed_digest() {
        let b = base();
        // The AI "repairs" the stale amount.
        let candidate: WorkflowDef = serde_json::from_value(json!({
            "name": "acme-checkout",
            "steps": [
                {"id": "open", "kind": "navigate", "payload": {"url": "https://app.acme.example/"}},
                {"id": "pay", "kind": "payment", "payload": {"amount_cents": 2999, "merchant": "ACME"}},
            ],
        }))
        .expect("candidate");
        let report = repair_gate(&b, &candidate);
        assert!(report.acceptable);
        assert!(!report.noop);
        let pay = report
            .diff
            .iter()
            .find(|d| d.step == "pay")
            .expect("pay diff");
        assert_eq!(pay.kind, ChangeKind::Changed);
        assert_ne!(pay.old_digest, pay.new_digest);
        // The untouched step is untouched — the diff is exact.
        let open = report
            .diff
            .iter()
            .find(|d| d.step == "open")
            .expect("open diff");
        assert_eq!(open.kind, ChangeKind::Unchanged);
    }

    #[test]
    fn invalid_candidates_are_refused_with_the_full_error_list() {
        let b = base();
        let candidate: WorkflowDef = serde_json::from_value(json!({
            "name": "acme-checkout",
            "steps": [
                {"id": "", "kind": "navigate", "payload": {"url": "https://acme.example/"}},
                {"id": "pay", "kind": " séance", "payload": {}},
                {"id": "pay", "kind": "payment", "payload": {"amount_cents": 1}},
            ],
        }))
        .expect("candidate parses as data");
        let report = repair_gate(&b, &candidate);
        assert!(!report.acceptable);
        assert!(report
            .errors
            .iter()
            .any(|e| e.contains("id must be non-empty")));
        assert!(report.errors.iter().any(|e| e.contains("kind must be")));
        assert!(report.errors.iter().any(|e| e.contains("duplicate id")));
    }

    #[test]
    fn added_and_removed_steps_are_diffed_in_order() {
        let b = base();
        let candidate: WorkflowDef = serde_json::from_value(json!({
            "name": "acme-checkout",
            "steps": [
                {"id": "open", "kind": "navigate", "payload": {"url": "https://app.acme.example/v2/"}},
                {"id": "verify", "kind": "download", "payload": {"url": "https://cdn.acme.example/r.pdf"}},
            ],
        }))
        .expect("candidate");
        let report = repair_gate(&b, &candidate);
        assert!(report.acceptable);
        let open = report.diff.iter().find(|d| d.step == "open").expect("open");
        assert_eq!(
            open.kind,
            ChangeKind::Changed,
            "URL change alters the digest"
        );
        assert!(report
            .diff
            .iter()
            .any(|d| d.step == "verify" && d.kind == ChangeKind::Added));
        assert!(report
            .diff
            .iter()
            .any(|d| d.step == "pay" && d.kind == ChangeKind::Removed));
    }

    #[test]
    fn require_acceptable_maps_failure_to_the_engine_error() {
        let b = base();
        let mut candidate = b.clone();
        candidate.steps.clear();
        assert!(require_acceptable(&b, &candidate).is_err());
        assert!(require_acceptable(&b, &b).is_ok());
    }
}
