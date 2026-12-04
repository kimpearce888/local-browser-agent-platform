//! Exclusive leases (PSD §3.3/§4, invariant 3/6): profile write leases with
//! clone-on-use, and the Live Viewer input lease (`agent | human | readonly`)
//! with viewport-lock implications.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::DomainError;
use crate::ids::LbapId;

/// Who currently owns the viewer input path for a browser session. Exactly
/// one holder at a time; `Readonly` is the idle default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputLease {
    /// The Python agent owns input; the human viewer is read-only and the
    /// viewport is locked (PITFALLS #4).
    Agent,
    /// A human owns input (takeover); the agent's external timer is paused
    /// while the run is `awaiting_human` or leased here (PITFALLS #5).
    Human,
    /// Passive observation only — no input is forwarded over CDP.
    Readonly,
}

impl InputLease {
    /// True when CDP input events from this holder may be forwarded.
    #[must_use]
    pub const fn can_send_input(self) -> bool {
        !matches!(self, Self::Readonly)
    }
}

/// The Live Viewer's lease holder state: either nobody (`Readonly` default)
/// or one named holder. `acquire` fails on conflict instead of stealing, so
/// an agent's input path can never be hijacked mid-run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewerLease {
    pub lease: InputLease,
    /// Some(holder) when `lease` is Agent or Human; None for Readonly.
    pub holder: Option<LbapId>,
    /// Viewport is locked while an agent is actively driving (PSD §3.3 #1).
    pub viewport_locked: bool,
}

impl Default for ViewerLease {
    fn default() -> Self {
        Self {
            lease: InputLease::Readonly,
            holder: None,
            viewport_locked: false,
        }
    }
}

impl ViewerLease {
    /// Acquire the lease for `holder`; fails if someone else holds it.
    pub fn acquire(&mut self, holder: LbapId, lease: InputLease) -> Result<(), DomainError> {
        if self.lease != InputLease::Readonly && self.holder != Some(holder) {
            return Err(DomainError::Conflict(format!(
                "viewer input is leased ({:?}) by another holder; steal is forbidden",
                self.lease
            )));
        }
        self.lease = lease;
        self.holder = Some(holder);
        self.viewport_locked = lease == InputLease::Agent;
        Ok(())
    }

    /// Release the lease; only the current holder may release.
    pub fn release(&mut self, holder: LbapId) -> Result<(), DomainError> {
        if self.holder != Some(holder) && self.lease != InputLease::Readonly {
            return Err(DomainError::Conflict(format!(
                "holder {holder} does not own the viewer lease"
            )));
        }
        *self = Self::default();
        Ok(())
    }
}

/// Exclusive write lease over a persistent profile (M1-08 clone-on-use:
/// writers always operate on a clone; commits CAS on `expected_revision`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileLease {
    pub profile_id: LbapId,
    /// Session holding the write lease, if any.
    pub holder: Option<LbapId>,
    pub acquired_at: Option<DateTime<Utc>>,
}

impl ProfileLease {
    #[must_use]
    pub fn new(profile_id: LbapId) -> Self {
        Self {
            profile_id,
            holder: None,
            acquired_at: None,
        }
    }

    #[must_use]
    pub const fn is_free(&self) -> bool {
        self.holder.is_none()
    }

    /// Acquire the exclusive write lease for a session.
    pub fn acquire(&mut self, session_id: LbapId) -> Result<(), DomainError> {
        match self.holder {
            Some(current) if current != session_id => Err(DomainError::Conflict(format!(
                "profile {} write lease held by session {current}",
                self.profile_id
            ))),
            Some(current) => Err(DomainError::Conflict(format!(
                "session {current} already holds the write lease (idempotent re-acquire is a bug, not a no-op)"
            ))),
            None => {
                self.holder = Some(session_id);
                self.acquired_at = Some(Utc::now());
                Ok(())
            }
        }
    }

    /// Release the lease; the session must verify the process tree was reaped
    /// first (`BrowserLifecycle::is_reaped`), enforced by the caller.
    pub fn release(&mut self, session_id: LbapId) -> Result<(), DomainError> {
        match self.holder {
            Some(current) if current == session_id => {
                self.holder = None;
                self.acquired_at = None;
                Ok(())
            }
            Some(current) => Err(DomainError::Conflict(format!(
                "profile {} lease held by session {current}, not {session_id}",
                self.profile_id
            ))),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewer_lease_is_exclusive_and_not_stealable() {
        let mut lease = ViewerLease::default();
        assert!(!lease.lease.can_send_input());
        let agent = LbapId::generate();
        let human = LbapId::generate();
        lease
            .acquire(agent, InputLease::Agent)
            .expect("agent takes lease");
        assert!(lease.viewport_locked, "viewport locks while agent drives");
        let err = lease
            .acquire(human, InputLease::Human)
            .expect_err("steal must fail");
        assert!(matches!(err, DomainError::Conflict(_)));
        lease
            .acquire(agent, InputLease::Human)
            .expect("same holder may switch role");
        assert!(!lease.viewport_locked, "human lease unlocks viewport");
        lease.release(agent).expect("current holder releases");
        assert_eq!(lease, ViewerLease::default());
        lease
            .acquire(human, InputLease::Human)
            .expect("human takes lease");
        let err = lease
            .release(agent)
            .expect_err("stale holder cannot release");
        assert!(matches!(err, DomainError::Conflict(_)));
        lease.release(human).expect("real holder releases");
        assert_eq!(lease, ViewerLease::default());
    }

    #[test]
    fn readonly_lease_never_sends_input() {
        assert!(!InputLease::Readonly.can_send_input());
        assert!(InputLease::Agent.can_send_input());
        assert!(InputLease::Human.can_send_input());
    }

    #[test]
    fn profile_lease_is_exclusive_per_session() {
        let mut lease = ProfileLease::new(LbapId::generate());
        assert!(lease.is_free());
        let a = LbapId::generate();
        let b = LbapId::generate();
        lease.acquire(a).expect("first acquire");
        assert!(!lease.is_free());
        assert!(lease.acquire(b).is_err(), "second session blocked");
        assert!(
            lease.acquire(a).is_err(),
            "double-acquire is a bug, not idempotent"
        );
        lease.release(b).expect_err("wrong releaser rejected");
        lease.release(a).expect("owner releases");
        assert!(lease.is_free());
        assert!(lease.acquired_at.is_none());
    }

    #[test]
    fn release_of_free_lease_is_idempotent() {
        let mut lease = ProfileLease::new(LbapId::generate());
        lease.release(LbapId::generate()).expect("free release ok");
    }

    #[test]
    fn leases_survive_serde_roundtrip() {
        let mut lease = ViewerLease::default();
        let holder = LbapId::generate();
        lease.acquire(holder, InputLease::Human).expect("acquire");
        let json = serde_json::to_string(&lease).expect("serialize");
        let back: ViewerLease = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, lease);
    }
}
