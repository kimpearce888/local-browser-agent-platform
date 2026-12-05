//! Session lifecycle, message-queue and workspace-file provenance types
//! (M2-01, ADR-022).
//!
//! `SessionState` mirrors the browser-use Cloud V4 `SessionInfo.status`
//! enum exactly (`queued | dispatching | running | completed | failed |
//! cancelled`) — the v4 compatibility layer (M2-02) maps 1:1 with no
//! translation. Human handoff remains a RUN-level state
//! (`RunState::AwaitingHuman`); a session is the durable anchor a run
//! executes against, not the agent loop itself.
//!
//! Message queue semantics (the TODO's contract, ADR-022):
//! - `append` → `pending`; an arriving `interrupt` SUPERSEDES older pending
//!   interrupts (only the newest interrupt matters).
//! - `reorder` rewrites delivery order among `pending` messages only.
//! - `cancel` before claim only: `pending -> cancelled`. Once a message is
//!   `dispatching` it is committed to the agent turn — the cancel window
//!   has closed.
//! - delivery is PULL-only at safe turn boundaries: the runner claims the
//!   next deliverable message (`pending -> dispatching`) between agent
//!   steps, then marks it `consumed` (or `failed`). Nothing is ever pushed
//!   mid-step.

use serde::{Deserialize, Serialize};

use crate::error::DomainError;

/// Durable session lifecycle, exactly the Cloud V4 `SessionInfo.status`
/// enum (ADR-022).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Queued,
    Dispatching,
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl SessionState {
    /// All legal transitions from `self`.
    #[must_use]
    pub fn legal_transitions(&self) -> &'static [SessionState] {
        match self {
            SessionState::Queued => &[SessionState::Dispatching, SessionState::Cancelled],
            SessionState::Dispatching => &[
                SessionState::Running,
                SessionState::Failed,
                SessionState::Cancelled,
            ],
            SessionState::Running => &[
                SessionState::Completed,
                SessionState::Failed,
                SessionState::Cancelled,
            ],
            SessionState::Completed | SessionState::Failed | SessionState::Cancelled => &[],
        }
    }

    /// True if `next` is a legal transition from `self`.
    #[must_use]
    pub fn can_transition_to(&self, next: SessionState) -> bool {
        self.legal_transitions().contains(&next)
    }

    /// Transition to `next`, `DomainError::InvalidLifecycle` on illegal moves.
    pub fn transition(&mut self, next: SessionState) -> Result<(), DomainError> {
        if !self.can_transition_to(next) {
            return Err(DomainError::InvalidLifecycle {
                entity: "session",
                from: self.to_string(),
                to: next.to_string(),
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
            SessionState::Completed | SessionState::Failed | SessionState::Cancelled
        )
    }
}

impl std::fmt::Display for SessionState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            SessionState::Queued => "queued",
            SessionState::Dispatching => "dispatching",
            SessionState::Running => "running",
            SessionState::Completed => "completed",
            SessionState::Failed => "failed",
            SessionState::Cancelled => "cancelled",
        };
        f.write_str(s)
    }
}

impl std::str::FromStr for SessionState {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let state = match s {
            "queued" => SessionState::Queued,
            "dispatching" => SessionState::Dispatching,
            "running" => SessionState::Running,
            "completed" => SessionState::Completed,
            "failed" => SessionState::Failed,
            "cancelled" => SessionState::Cancelled,
            other => return Err(format!("unknown session status '{other}'")),
        };
        Ok(state)
    }
}

/// How a queued message is meant to affect the agent (Cloud V4 modes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageMode {
    /// Deliver at the next safe turn boundary, in order.
    Queue,
    /// Steering correction for the NEXT step boundary.
    Steer,
    /// Urgent: pauses the loop and injects at the next boundary; supersedes
    /// older pending interrupts on append.
    Interrupt,
    /// Message delivered only after an explicit confirmation.
    Confirmed,
}

impl std::fmt::Display for MessageMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            MessageMode::Queue => "queue",
            MessageMode::Steer => "steer",
            MessageMode::Interrupt => "interrupt",
            MessageMode::Confirmed => "confirmed",
        };
        f.write_str(s)
    }
}

impl std::str::FromStr for MessageMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mode = match s {
            "queue" => MessageMode::Queue,
            "steer" => MessageMode::Steer,
            "interrupt" => MessageMode::Interrupt,
            "confirmed" => MessageMode::Confirmed,
            other => return Err(format!("unknown message mode '{other}'")),
        };
        Ok(mode)
    }
}

/// Queue message lifecycle (Cloud V4 `QueuedMessage.status` enum).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageStatus {
    Pending,
    Dispatching,
    Consumed,
    Cancelled,
    Superseded,
    Failed,
}

impl MessageStatus {
    /// All legal transitions from `self`.
    #[must_use]
    pub fn legal_transitions(&self) -> &'static [MessageStatus] {
        match self {
            MessageStatus::Pending => &[
                MessageStatus::Dispatching,
                MessageStatus::Cancelled,
                MessageStatus::Superseded,
            ],
            MessageStatus::Dispatching => &[MessageStatus::Consumed, MessageStatus::Failed],
            MessageStatus::Consumed
            | MessageStatus::Cancelled
            | MessageStatus::Superseded
            | MessageStatus::Failed => &[],
        }
    }

    /// True if `next` is a legal transition from `self`.
    #[must_use]
    pub fn can_transition_to(&self, next: MessageStatus) -> bool {
        self.legal_transitions().contains(&next)
    }
}

impl std::str::FromStr for MessageStatus {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let status = match s {
            "pending" => MessageStatus::Pending,
            "dispatching" => MessageStatus::Dispatching,
            "consumed" => MessageStatus::Consumed,
            "cancelled" => MessageStatus::Cancelled,
            "superseded" => MessageStatus::Superseded,
            "failed" => MessageStatus::Failed,
            other => return Err(format!("unknown message status '{other}'")),
        };
        Ok(status)
    }
}

impl std::fmt::Display for MessageStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            MessageStatus::Pending => "pending",
            MessageStatus::Dispatching => "dispatching",
            MessageStatus::Consumed => "consumed",
            MessageStatus::Cancelled => "cancelled",
            MessageStatus::Superseded => "superseded",
            MessageStatus::Failed => "failed",
        };
        f.write_str(s)
    }
}

/// How a workspace file entered the workspace (ADR-022 provenance).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileProvenance {
    /// Uploaded by a human/client through the API.
    Upload,
    /// Staged before the run (mounted into the browser workspace at start).
    Staging,
    /// Produced by the agent (download from the browser session).
    Download,
}

impl std::fmt::Display for FileProvenance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            FileProvenance::Upload => "upload",
            FileProvenance::Staging => "staging",
            FileProvenance::Download => "download",
        };
        f.write_str(s)
    }
}

impl std::str::FromStr for FileProvenance {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let p = match s {
            "upload" => FileProvenance::Upload,
            "staging" => FileProvenance::Staging,
            "download" => FileProvenance::Download,
            other => return Err(format!("unknown file provenance '{other}'")),
        };
        Ok(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_happy_path_and_cancels() {
        let mut s = SessionState::Queued;
        s.transition(SessionState::Dispatching)
            .expect("queued->dispatching");
        s.transition(SessionState::Running)
            .expect("dispatching->running");
        s.transition(SessionState::Completed)
            .expect("running->completed");
        assert!(s.is_terminal());

        let mut s = SessionState::Queued;
        s.transition(SessionState::Cancelled)
            .expect("queued->cancelled");
        let mut s = SessionState::Running;
        s.transition(SessionState::Failed).expect("running->failed");
    }

    #[test]
    fn session_illegal_moves_rejected() {
        let mut s = SessionState::Queued;
        assert!(s.transition(SessionState::Running).is_err());
        assert!(s.transition(SessionState::Completed).is_err());
        let mut s = SessionState::Completed;
        assert!(s.transition(SessionState::Running).is_err());
        // The error carries the entity name.
        let err = s.transition(SessionState::Running).unwrap_err();
        assert!(err.to_string().contains("illegal session lifecycle"));
    }

    #[test]
    fn session_serde_and_fromstr_roundtrip() {
        assert_eq!(
            serde_json::to_string(&SessionState::Dispatching).unwrap(),
            "\"dispatching\""
        );
        for state in [
            SessionState::Queued,
            SessionState::Running,
            SessionState::Cancelled,
        ] {
            assert_eq!(state.to_string().parse::<SessionState>().unwrap(), state);
        }
        assert!("paused".parse::<SessionState>().is_err());
    }

    #[test]
    fn message_status_graph_enforces_cancel_before_claim() {
        // pending can still be cancelled or superseded...
        assert!(MessageStatus::Pending.can_transition_to(MessageStatus::Cancelled));
        assert!(MessageStatus::Pending.can_transition_to(MessageStatus::Superseded));
        // ...claimed messages are committed: only consumed/failed remain.
        assert!(!MessageStatus::Dispatching.can_transition_to(MessageStatus::Cancelled));
        assert!(MessageStatus::Dispatching.can_transition_to(MessageStatus::Consumed));
        assert!(MessageStatus::Dispatching.can_transition_to(MessageStatus::Failed));
        // Terminals absorb nothing.
        for terminal in [
            MessageStatus::Consumed,
            MessageStatus::Cancelled,
            MessageStatus::Superseded,
            MessageStatus::Failed,
        ] {
            assert!(terminal.legal_transitions().is_empty());
            assert!(!terminal.can_transition_to(MessageStatus::Pending));
        }
    }

    #[test]
    fn message_mode_and_provenance_roundtrip() {
        for mode in [
            MessageMode::Queue,
            MessageMode::Steer,
            MessageMode::Interrupt,
            MessageMode::Confirmed,
        ] {
            assert_eq!(mode.to_string().parse::<MessageMode>().unwrap(), mode);
        }
        for p in [
            FileProvenance::Upload,
            FileProvenance::Staging,
            FileProvenance::Download,
        ] {
            assert_eq!(p.to_string().parse::<FileProvenance>().unwrap(), p);
        }
        assert!(serde_json::to_string(&FileProvenance::Staging).unwrap() == "\"staging\"");
        assert!("ghost".parse::<MessageMode>().is_err());
    }
}
