//! Core LBAP entities (PSD §1/§4): sessions, browser instances, and
//! persistent profiles. IDs are UUIDv7; statuses are the single source of
//! truth mirrored in storage (`M1-02`) and the API (`M2-02`).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::DomainError;
use crate::ids::LbapId;
use crate::state::RunState;

/// A durable agent session: one browser + one active run lineage
/// (`Browser(cdp_url=...)` flows from the browser to the worker, never back).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub id: LbapId,
    pub title: String,
    pub state: RunState,
    pub browser_id: Option<LbapId>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Session {
    /// Create a session in the `created` state with no browser attached yet.
    pub fn new(title: impl Into<String>) -> Self {
        let now = Utc::now();
        Self {
            id: LbapId::generate(),
            title: title.into(),
            state: RunState::Created,
            browser_id: None,
            created_at: now,
            updated_at: now,
        }
    }

    /// Attach a browser (supervisor-provisioned Chromium, ADR-002).
    pub fn attach_browser(&mut self, browser_id: LbapId) -> Result<(), DomainError> {
        if self.browser_id.is_some() {
            return Err(DomainError::Conflict(format!(
                "session {} already owns browser {} — one active browser per session",
                self.id, browser_id
            )));
        }
        self.browser_id = Some(browser_id);
        self.touch();
        Ok(())
    }

    /// Advance the session's run state through the legal graph.
    pub fn transition(&mut self, next: RunState) -> Result<(), DomainError> {
        self.state.transition(next)?;
        self.touch();
        Ok(())
    }

    fn touch(&mut self) {
        self.updated_at = Utc::now();
    }
}

/// Lifecycle of one Rust-owned Chromium process tree (PSD §3.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserLifecycle {
    Provisioning,
    Ready,
    Attached,
    Draining,
    Released,
    Crashed,
}

impl BrowserLifecycle {
    #[must_use]
    pub fn legal_transitions(&self) -> &'static [BrowserLifecycle] {
        match self {
            Self::Provisioning => &[Self::Ready, Self::Crashed],
            Self::Ready => &[Self::Attached, Self::Draining, Self::Crashed],
            Self::Attached => &[Self::Ready, Self::Crashed],
            Self::Draining => &[Self::Released, Self::Crashed],
            Self::Released | Self::Crashed => &[],
        }
    }

    pub fn transition(&mut self, next: Self) -> Result<(), DomainError> {
        if !self.legal_transitions().contains(&next) {
            return Err(DomainError::InvalidLifecycle {
                entity: "browser",
                from: format!("{self:?}"),
                to: format!("{next:?}"),
            });
        }
        *self = next;
        Ok(())
    }

    /// A released or crashed tree must have been fully reaped before the
    /// profile lease can be handed out again (PITFALLS #4/§3.3 teardown).
    #[must_use]
    pub const fn is_reaped(&self) -> bool {
        matches!(self, Self::Released | Self::Crashed)
    }
}

/// A persistent, versioned browser profile with exclusive write leasing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub id: LbapId,
    pub name: String,
    /// Monotonic snapshot revision; increments on every CAS commit (M1-08).
    pub revision: u64,
    pub created_at: DateTime<Utc>,
}

impl Profile {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: LbapId::generate(),
            name: name.into(),
            revision: 0,
            created_at: Utc::now(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_attach_is_single_owner() {
        let mut s = Session::new("research run");
        assert_eq!(s.state, RunState::Created);
        let b1 = LbapId::generate();
        let b2 = LbapId::generate();
        s.attach_browser(b1).expect("first attach");
        assert_eq!(s.browser_id, Some(b1));
        let err = s
            .attach_browser(b2)
            .expect_err("second attach must conflict");
        assert!(matches!(err, DomainError::Conflict(_)));
        s.transition(RunState::Validating).expect("state walk");
    }

    #[test]
    fn browser_lifecycle_walks_provision_release() {
        let mut b = BrowserLifecycle::Provisioning;
        b.transition(BrowserLifecycle::Ready).expect("ready");
        b.transition(BrowserLifecycle::Attached).expect("attach");
        b.transition(BrowserLifecycle::Ready).expect("detach");
        b.transition(BrowserLifecycle::Draining).expect("drain");
        b.transition(BrowserLifecycle::Released).expect("release");
        assert!(b.is_reaped());
        assert!(b.transition(BrowserLifecycle::Attached).is_err());
    }

    #[test]
    fn browser_crash_path_is_legal_and_reaped() {
        let mut b = BrowserLifecycle::Ready;
        b.transition(BrowserLifecycle::Crashed).expect("crash");
        assert!(b.is_reaped());
        assert!(b.transition(BrowserLifecycle::Ready).is_err());
    }

    #[test]
    fn profile_starts_at_revision_zero() {
        let p = Profile::new("work-login");
        assert_eq!(p.revision, 0);
        assert!(!p.name.is_empty());
    }
}
