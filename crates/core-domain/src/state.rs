//! Run lifecycle state machine (PSD §4).
//!
//! Legal graph (from the spec):
//! `created -> validating -> queued -> provisioning -> running <->
//!  awaiting_human -> completed | failed | timed_out | cancelled |
//!  interrupted -> recovery_required`.
//!
//! Execution status and task success are NEVER collapsed: `RunState` models
//! execution status only; success/judgement live in separate result fields.

use serde::{Deserialize, Serialize};

use crate::error::DomainError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Created,
    Validating,
    Queued,
    Provisioning,
    Running,
    AwaitingHuman,
    Completed,
    Failed,
    TimedOut,
    Cancelled,
    Interrupted,
    RecoveryRequired,
}

impl RunState {
    /// All legal transitions from `self`, per the PSD §4 graph.
    #[must_use]
    pub fn legal_transitions(&self) -> &'static [RunState] {
        match self {
            RunState::Created => &[RunState::Validating, RunState::Cancelled],
            RunState::Validating => &[RunState::Queued, RunState::Failed, RunState::Cancelled],
            RunState::Queued => &[RunState::Provisioning, RunState::Cancelled],
            RunState::Provisioning => &[RunState::Running, RunState::Failed, RunState::Cancelled],
            RunState::Running => &[
                RunState::AwaitingHuman,
                RunState::Completed,
                RunState::Failed,
                RunState::TimedOut,
                RunState::Cancelled,
                RunState::Interrupted,
            ],
            RunState::AwaitingHuman => &[RunState::Running, RunState::Cancelled],
            RunState::Completed
            | RunState::Failed
            | RunState::TimedOut
            | RunState::Cancelled
            | RunState::RecoveryRequired => &[],
            RunState::Interrupted => &[RunState::RecoveryRequired],
        }
    }

    /// True if `next` is a legal transition from `self`.
    #[must_use]
    pub fn can_transition_to(&self, next: RunState) -> bool {
        self.legal_transitions().contains(&next)
    }

    /// Transition to `next`, returning `DomainError::InvalidTransition` on
    /// illegal moves. Terminal states absorb nothing.
    pub fn transition(&mut self, next: RunState) -> Result<(), DomainError> {
        if !self.can_transition_to(next) {
            return Err(DomainError::InvalidTransition {
                from: *self,
                to: next,
            });
        }
        *self = next;
        Ok(())
    }

    /// Terminal states never leave their bucket once reached.
    #[must_use]
    pub const fn is_terminal(&self) -> bool {
        matches!(
            self,
            RunState::Completed
                | RunState::Failed
                | RunState::TimedOut
                | RunState::Cancelled
                | RunState::RecoveryRequired
        )
    }

    /// Worker crash / infrastructure loss markers (recorded as `interrupted`
    /// upstream — never falsely claimed as restored).
    #[must_use]
    pub const fn is_recoverable_crash(&self) -> bool {
        matches!(self, RunState::Interrupted)
    }
}

impl std::fmt::Display for RunState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            RunState::Created => "created",
            RunState::Validating => "validating",
            RunState::Queued => "queued",
            RunState::Provisioning => "provisioning",
            RunState::Running => "running",
            RunState::AwaitingHuman => "awaiting_human",
            RunState::Completed => "completed",
            RunState::Failed => "failed",
            RunState::TimedOut => "timed_out",
            RunState::Cancelled => "cancelled",
            RunState::Interrupted => "interrupted",
            RunState::RecoveryRequired => "recovery_required",
        };
        f.write_str(s)
    }
}

impl std::str::FromStr for RunState {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let state = match s {
            "created" => RunState::Created,
            "validating" => RunState::Validating,
            "queued" => RunState::Queued,
            "provisioning" => RunState::Provisioning,
            "running" => RunState::Running,
            "awaiting_human" => RunState::AwaitingHuman,
            "completed" => RunState::Completed,
            "failed" => RunState::Failed,
            "timed_out" => RunState::TimedOut,
            "cancelled" => RunState::Cancelled,
            "interrupted" => RunState::Interrupted,
            "recovery_required" => RunState::RecoveryRequired,
            other => return Err(format!("unknown run status '{other}'")),
        };
        Ok(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_legal(from: RunState, to: RunState) {
        assert!(
            from.can_transition_to(to),
            "expected {from} -> {to} to be legal"
        );
    }

    fn assert_illegal(from: RunState, to: RunState) {
        assert!(
            !from.can_transition_to(to),
            "expected {from} -> {to} to be illegal"
        );
    }

    #[test]
    fn happy_path_walks_the_spec_graph() {
        let mut s = RunState::Created;
        for next in [
            RunState::Validating,
            RunState::Queued,
            RunState::Provisioning,
            RunState::Running,
            RunState::Completed,
        ] {
            assert_legal(s, next);
            s.transition(next).expect("happy path must succeed");
        }
        assert!(s.is_terminal());
    }

    #[test]
    fn awaiting_human_round_trip_and_human_cancel() {
        let mut s = RunState::Running;
        assert_legal(s, RunState::AwaitingHuman);
        s.transition(RunState::AwaitingHuman).expect("enter HIL");
        // Human intervention resumes the run (timeout-safe awaited handoff).
        s.transition(RunState::Running).expect("resume after HIL");
        s.transition(RunState::AwaitingHuman).expect("re-enter HIL");
        // Or the human cancels the run cleanly at the checkpoint.
        s.transition(RunState::Cancelled).expect("cancel at HIL");
    }

    #[test]
    fn interrupted_goes_only_to_recovery_required() {
        let mut s = RunState::Running;
        s.transition(RunState::Interrupted).expect("worker crash");
        assert!(s.is_recoverable_crash());
        assert_illegal(s, RunState::Running);
        assert_illegal(s, RunState::Completed);
        s.transition(RunState::RecoveryRequired)
            .expect("crash must land in recovery");
        assert!(s.is_terminal());
    }

    #[test]
    fn terminal_states_absorb_nothing() {
        for terminal in [
            RunState::Completed,
            RunState::Failed,
            RunState::TimedOut,
            RunState::Cancelled,
            RunState::RecoveryRequired,
        ] {
            for next in [
                RunState::Created,
                RunState::Running,
                RunState::Completed,
                RunState::Failed,
            ] {
                assert_illegal(terminal, next);
            }
            let mut s = terminal;
            assert!(s.transition(RunState::Running).is_err());
        }
    }

    #[test]
    fn jumps_are_illegal() {
        assert_illegal(RunState::Created, RunState::Running);
        assert_illegal(RunState::Queued, RunState::Completed);
        assert_illegal(RunState::Validating, RunState::AwaitingHuman);
    }

    #[test]
    fn serde_uses_snake_case() {
        assert_eq!(
            serde_json::to_string(&RunState::AwaitingHuman).unwrap(),
            "\"awaiting_human\""
        );
        let back: RunState = serde_json::from_str("\"timed_out\"").unwrap();
        assert_eq!(back, RunState::TimedOut);
    }

    #[test]
    fn from_str_roundtrips_display_and_rejects_unknown() {
        for state in [
            RunState::Created,
            RunState::AwaitingHuman,
            RunState::TimedOut,
            RunState::RecoveryRequired,
        ] {
            assert_eq!(state.to_string().parse::<RunState>().unwrap(), state);
        }
        assert!("vanished".parse::<RunState>().is_err());
        assert!("".parse::<RunState>().is_err());
    }
}
