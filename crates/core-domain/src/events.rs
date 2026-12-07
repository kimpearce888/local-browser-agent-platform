//! Durable event envelope (PSD §4: monotonic `(run_id, sequence)` committed
//! transactionally with state changes).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::LbapId;

/// Kinds of durable events emitted by the run supervisor. The list grows with
/// milestones; every variant maps 1:1 to a `run_events` row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    RunCreated,
    RunStateChanged,
    RunHumanLeaseAcquired,
    RunHumanLeaseReleased,
    RunOutputItem,
    RunCompleted,
    RunFailed,
    BrowserSessionAttached,
    BrowserSessionReleased,
    LlmTurnStarted,
    LlmTurnFinished,
    // M3-04 (ADR-037): approval engine lifecycle, one event per
    // transition so the run's event log is the audit trail.
    RunApprovalRequested,
    RunApprovalGranted,
    RunApprovalDenied,
    RunApprovalConsumed,
    // M3-05 (ADR-038): workflow execution + schedule lifecycle.
    WorkflowExecutionStarted,
    WorkflowExecutionAwaitingApproval,
    WorkflowExecutionCompleted,
    WorkflowExecutionResumed,
    WorkflowExecutionFailed,
    ScheduleFired,
    // M3-06 (ADR-039): multi-agent team orchestration lifecycle.
    TeamExecutionStarted,
    TeamTaskCompleted,
    TeamTaskFailed,
    TeamHandoffRecorded,
}

/// One durable, append-only event. `sequence` must be monotonically
/// increasing per `run_id` with no gaps, enforced by the storage layer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub run_id: LbapId,
    pub sequence: i64,
    pub occurred_at: DateTime<Utc>,
    pub kind: EventKind,
    /// JSON payload; schema is per-`kind` and versioned alongside milestones.
    pub payload_json: serde_json::Value,
}

impl EventEnvelope {
    /// Build a new envelope; sequence starts at 1 for a run's first event.
    #[must_use]
    pub fn new(
        run_id: LbapId,
        sequence: i64,
        kind: EventKind,
        payload_json: serde_json::Value,
    ) -> Self {
        Self {
            run_id,
            sequence,
            occurred_at: Utc::now(),
            kind,
            payload_json,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn envelope_serializes_compactly_and_roundtrips() {
        let env = EventEnvelope::new(
            LbapId::generate(),
            7,
            EventKind::RunStateChanged,
            json!({"from": "queued", "to": "provisioning"}),
        );
        let json = serde_json::to_string(&env).expect("serialize");
        assert!(json.contains("\"run_state_changed\""));
        assert!(json.contains("\"sequence\":7"));
        let back: EventEnvelope = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, env);
    }

    #[test]
    fn every_kind_serializes_snake_case() {
        for kind in [
            EventKind::RunCreated,
            EventKind::RunStateChanged,
            EventKind::RunHumanLeaseAcquired,
            EventKind::RunHumanLeaseReleased,
            EventKind::RunOutputItem,
            EventKind::RunCompleted,
            EventKind::RunFailed,
            EventKind::BrowserSessionAttached,
            EventKind::BrowserSessionReleased,
            EventKind::LlmTurnStarted,
            EventKind::LlmTurnFinished,
        ] {
            let s = serde_json::to_string(&kind).expect("kind serializes");
            assert!(s.starts_with('"') && s.ends_with('"'), "{s}");
            let back: EventKind = serde_json::from_str(&s).expect("kind roundtrips");
            assert_eq!(back, kind);
        }
    }
}
