//! Error taxonomy shared across all LBAP crates (PSD §4).

use thiserror::Error;

use crate::state::RunState;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DomainError {
    /// A state machine transition violated the legal transition table.
    #[error("illegal state transition: {from} -> {to}")]
    InvalidTransition { from: RunState, to: RunState },

    /// A non-run lifecycle (browser tree, profile lease…) made an illegal move.
    #[error("illegal {entity} lifecycle transition: {from} -> {to}")]
    InvalidLifecycle {
        entity: &'static str,
        from: String,
        to: String,
    },

    /// Input failed validation (bad ID, empty name, out-of-range number…).
    #[error("validation failed: {0}")]
    Validation(String),

    /// Referenced entity does not exist.
    #[error("entity not found: {0}")]
    NotFound(String),

    /// Concurrent or conflicting mutation (e.g. double-owned lease).
    #[error("conflict: {0}")]
    Conflict(String),

    /// Wrapping variant so crates can bubble foreign errors without lossy strings.
    #[error("internal error: {0}")]
    Internal(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_messages_are_actionable() {
        let err = DomainError::InvalidTransition {
            from: RunState::Completed,
            to: RunState::Running,
        };
        assert_eq!(
            err.to_string(),
            "illegal state transition: completed -> running"
        );
        assert_eq!(
            DomainError::NotFound("run 42".to_string()).to_string(),
            "entity not found: run 42"
        );
    }
}
