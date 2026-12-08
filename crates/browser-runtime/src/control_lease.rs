//! Exclusive control lease and timeout-safe human handoff (PSD §3.3,
//! M1-09, ADR-019).
//!
//! Exactly ONE controller drives a browser at a time: the agent (during a
//! run) or a human (takeover). While the agent controls, the viewport is
//! locked and human viewers stay read-only (their capability is
//! `Viewer`; the lease check is the policy layer, the capability token
//! the enforcement layer). Handoff is bounded: `begin_takeover` returns
//! a standalone `TakeoverWaiter` (it holds NO lease borrow, so the human
//! side can accept concurrently on the shared lease); awaiting past the
//! deadline checkpoints and lets the run CONTINUE — handoff machinery
//! never wedges or kills an agent run.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::timeout;

use core_domain::LbapId;

/// Who currently drives the browser.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Controller {
    Agent,
    Human,
}

/// A durable marker for "the run parked here" when a takeover times out.
/// The event layer records it (storage `run_events`); the run continues
/// from its checkpointed state instead of dying.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CheckpointMark {
    pub session_id: LbapId,
    pub checkpointed_at: String,
    /// Why the checkpoint was taken ("handoff_timeout" today).
    pub reason: String,
}

/// Outcome of an awaited takeover request.
#[derive(Debug, Clone, PartialEq)]
pub enum HandoffOutcome {
    /// A human accepted within the deadline and now controls.
    HandedOff,
    /// Deadline hit: the checkpoint sink ran, the run continues.
    TimedOut(CheckpointMark),
}

/// Records a checkpoint when a handoff times out. Wired to the event
/// layer; a no-op sink is a legitimate choice for tests.
pub type CheckpointSink = Box<dyn Fn(&CheckpointMark) + Send + Sync>;

type SharedSink = Arc<Mutex<Option<CheckpointSink>>>;

#[derive(Debug, thiserror::Error)]
pub enum ControlLeaseError {
    #[error("control is held by {0:?}; release first")]
    Held(Controller),

    #[error("no takeover request is pending for session {0}")]
    NoPendingRequest(LbapId),

    #[error("session {0} does not hold the control lease")]
    NotHolder(LbapId),

    #[error("a secondary observer already holds the observer slot")]
    ObserverSlotTaken,

    #[error("no secondary observer is attached")]
    ObserverNotHeld,

    #[error("event {0:?} is outside the observer scope (fail closed)")]
    EventOutOfScope(String),
}

/// What a scoped secondary observer may SEE (M4-04, ADR-044 §2).
/// Membership is explicit: anything not listed is refused — the
/// "scoped" in scoped secondary observer is enforced here, once.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ObserverScope {
    events: std::collections::BTreeSet<String>,
}

impl ObserverScope {
    /// Wrap an explicit allow-list (used by tests and future scopes).
    pub fn from_events(events: &[&str]) -> Self {
        Self {
            events: events.iter().map(|e| (*e).to_string()).collect(),
        }
    }

    /// Agentcard checkout interception (PSD §3.3 item 4): the three
    /// network-observation events ONLY — never input, never screencast.
    pub fn checkout_interception() -> Self {
        Self::from_events(&[
            "Fetch.requestPaused",
            "Network.requestWillBeSent",
            "Network.responseReceived",
        ])
    }

    /// Live inspection of the screencast fan-out (frame copies; the
    /// observer still sends NOTHING).
    pub fn live_inspection() -> Self {
        Self::from_events(&["screencast.frames"])
    }

    #[must_use]
    pub fn allows_event(&self, event: &str) -> bool {
        self.events.contains(event)
    }

    #[must_use]
    pub fn events(&self) -> Vec<&str> {
        self.events.iter().map(String::as_str).collect()
    }
}

/// Exclusive, single-process control lease with viewport lock.
///
/// In-process by design (M1: one supervisor owns one browser tree); the
/// multi-host split in M4 replaces this with a leased network resource.
pub struct ControlLease {
    session: LbapId,
    controller: Option<Controller>,
    /// The SECONDARY slot (M4-04): independent of `controller` — an
    /// observer coexists with whoever drives the browser, holds no
    /// input rights, and never appears in `controller()`.
    observer_scope: Option<ObserverScope>,
    viewport_locked: bool,
    pending_tx: watch::Sender<Option<LbapId>>,
    pending_rx: watch::Receiver<Option<LbapId>>,
    checkpoint_sink: SharedSink,
}

impl ControlLease {
    #[must_use]
    pub fn new(session: LbapId) -> Self {
        let (tx, rx) = watch::channel(None);
        Self {
            session,
            controller: None,
            observer_scope: None,
            viewport_locked: false,
            pending_tx: tx,
            pending_rx: rx,
            checkpoint_sink: Arc::new(Mutex::new(None)),
        }
    }

    /// Attach the scoped secondary observer (CONCURRENT with the
    /// primary lease — that is the point). One observer per session.
    ///
    /// # Errors
    /// `ObserverSlotTaken` when an observer is already attached.
    pub fn acquire_secondary(&mut self, scope: ObserverScope) -> Result<(), ControlLeaseError> {
        if self.observer_scope.is_some() {
            return Err(ControlLeaseError::ObserverSlotTaken);
        }
        self.observer_scope = Some(scope);
        Ok(())
    }

    /// Detach the secondary observer; stateless — any caller with the
    /// lease handle may detach (the observer holds no rights to lose).
    ///
    /// # Errors
    /// `ObserverNotHeld` when nobody is attached.
    pub fn release_secondary(&mut self) -> Result<(), ControlLeaseError> {
        match self.observer_scope.take() {
            Some(_) => Ok(()),
            None => Err(ControlLeaseError::ObserverNotHeld),
        }
    }

    /// The attached observer scope, if any.
    #[must_use]
    pub const fn observer_scope(&self) -> Option<&ObserverScope> {
        self.observer_scope.as_ref()
    }

    /// Install the checkpoint sink invoked when a handoff times out.
    pub fn set_checkpoint_sink(&mut self, sink: CheckpointSink) {
        *self.checkpoint_sink.lock().expect("sink lock") = Some(sink);
    }

    #[must_use]
    pub const fn session(&self) -> &LbapId {
        &self.session
    }

    #[must_use]
    pub const fn controller(&self) -> Option<Controller> {
        self.controller
    }

    /// Viewport lock (PSD §3.3): on while the agent drives; the human
    /// controller unlocks it by taking control.
    #[must_use]
    pub const fn viewport_locked(&self) -> bool {
        self.viewport_locked
    }

    /// Acquire control for a kind (exclusive; idempotent re-acquire is a
    /// bug, matching the ProfileLease discipline).
    ///
    /// # Errors
    /// `Held` when a controller already holds the lease.
    pub fn acquire(&mut self, who: Controller) -> Result<(), ControlLeaseError> {
        match self.controller {
            Some(current) => Err(ControlLeaseError::Held(current)),
            None => {
                self.controller = Some(who);
                self.viewport_locked = who == Controller::Agent;
                Ok(())
            }
        }
    }

    /// Release control; only the holder may release.
    ///
    /// # Errors
    /// `Held` when another kind holds it; `NotHolder` when nobody does.
    pub fn release(&mut self, who: Controller) -> Result<(), ControlLeaseError> {
        match self.controller {
            Some(current) if current == who => {
                self.controller = None;
                self.viewport_locked = false;
                Ok(())
            }
            Some(current) => Err(ControlLeaseError::Held(current)),
            None => Err(ControlLeaseError::NotHolder(self.session)),
        }
    }

    /// Whether human input may drive the browser right now.
    #[must_use]
    pub fn human_input_allowed(&self) -> bool {
        self.controller == Some(Controller::Human)
    }

    /// Open a takeover request and return the waiter. The request stays
    /// pending until a human accepts (`accept_takeover`), the waiter
    /// times out (checkpoint fallback), or the lease is dropped.
    pub fn begin_takeover(&mut self) -> TakeoverWaiter {
        self.pending_tx.send_replace(Some(self.session));
        TakeoverWaiter {
            session: self.session,
            tx: self.pending_tx.clone(),
            rx: self.pending_rx.clone(),
            sink: Arc::clone(&self.checkpoint_sink),
        }
    }

    /// A human accepts a pending takeover request and becomes
    /// `Controller::Human` (viewport unlocks). The AGENT YIELDS AT THE
    /// HANDOFF POINT first — accepting while control is still held is
    /// refused, keeping the exclusive discipline even mid-handoff.
    ///
    /// # Errors
    /// `NoPendingRequest` when nobody is waiting; `Held` while a
    /// controller still holds the lease (the agent must release at the
    /// handoff point before the human side accepts).
    pub fn accept_takeover(&mut self) -> Result<(), ControlLeaseError> {
        if self.pending_rx.borrow().is_none() {
            return Err(ControlLeaseError::NoPendingRequest(self.session));
        }
        match self.controller {
            Some(current) => Err(ControlLeaseError::Held(current)),
            None => {
                self.controller = Some(Controller::Human);
                self.viewport_locked = false;
                self.pending_tx.send_replace(None);
                Ok(())
            }
        }
    }
}

/// Standalone await for one takeover request. Holds no lease borrow: the
/// human side can accept on the shared lease while this awaits.
pub struct TakeoverWaiter {
    session: LbapId,
    tx: watch::Sender<Option<LbapId>>,
    rx: watch::Receiver<Option<LbapId>>,
    sink: SharedSink,
}

impl std::fmt::Debug for TakeoverWaiter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TakeoverWaiter")
            .field("session", &self.session)
            .finish_non_exhaustive()
    }
}

impl TakeoverWaiter {
    /// Await acceptance up to `deadline`.
    ///
    /// - Accepted in time → `HandedOff` (check `lease.controller()` to
    ///   confirm `Human`).
    /// - Deadline hit → checkpoint sink runs, pending clears,
    ///   `TimedOut(mark)` returned; the current controller is untouched.
    pub async fn await_outcome(self, deadline: Duration) -> HandoffOutcome {
        let outcome = match timeout(deadline, Self::wait_accepted(&mut self.rx_clone())).await {
            Ok(()) => HandoffOutcome::HandedOff,
            Err(_elapsed) => {
                let mark = CheckpointMark {
                    session_id: self.session,
                    checkpointed_at: chrono::Utc::now().to_rfc3339(),
                    reason: "handoff_timeout".to_string(),
                };
                if let Some(sink) = self.sink.lock().expect("sink lock").as_ref() {
                    sink(&mark);
                }
                HandoffOutcome::TimedOut(mark)
            }
        };
        self.tx.send_replace(None);
        outcome
    }

    fn rx_clone(&self) -> watch::Receiver<Option<LbapId>> {
        self.rx.clone()
    }

    async fn wait_accepted(rx: &mut watch::Receiver<Option<LbapId>>) {
        loop {
            if rx.borrow_and_update().is_none() {
                // The only cleaner besides this waiter's own timeout
                // path is accept_takeover — so None means accepted.
                return;
            }
            if rx.changed().await.is_err() {
                return; // sender dropped
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn lease() -> ControlLease {
        ControlLease::new(LbapId::generate())
    }

    #[tokio::test]
    async fn lease_is_exclusive_and_viewport_lock_tracks_the_agent() {
        let mut lease = lease();
        assert!(lease.controller().is_none());
        assert!(!lease.viewport_locked());

        lease.acquire(Controller::Agent).expect("agent acquires");
        assert!(lease.viewport_locked(), "agent run locks the viewport");
        assert!(!lease.human_input_allowed());

        let dup = lease.acquire(Controller::Human).expect_err("exclusive");
        assert!(matches!(dup, ControlLeaseError::Held(Controller::Agent)));

        lease.release(Controller::Agent).expect("release");
        assert!(!lease.viewport_locked());

        lease.acquire(Controller::Human).expect("human acquires");
        assert!(!lease.viewport_locked(), "human control unlocks");
        assert!(lease.human_input_allowed());
    }

    #[tokio::test]
    async fn release_requires_the_holder() {
        let mut lease = lease();
        let err = lease.release(Controller::Agent).expect_err("not held");
        assert!(matches!(err, ControlLeaseError::NotHolder(_)));
        lease.acquire(Controller::Human).expect("human");
        let err = lease.release(Controller::Agent).expect_err("wrong holder");
        assert!(matches!(err, ControlLeaseError::Held(Controller::Human)));
    }

    #[tokio::test]
    async fn takeover_in_time_hands_off() {
        // Shared across the "run" and the "human UI" concurrently, like
        // the api-server will hold it.
        let lease = Arc::new(tokio::sync::Mutex::new(lease()));
        lease
            .lock()
            .await
            .acquire(Controller::Agent)
            .expect("agent");

        let human = Arc::clone(&lease);
        let acceptor = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            let mut lease = human.lock().await;
            lease.accept_takeover()
        });

        // The run reaches its handoff point: begin, YIELD, then wait.
        // The agent yield must happen BEFORE the human accepts.
        let waiter = lease.lock().await.begin_takeover();
        lease
            .lock()
            .await
            .release(Controller::Agent)
            .expect("agent yields at the handoff point");
        let outcome = waiter.await_outcome(Duration::from_secs(2)).await;
        assert_eq!(outcome, HandoffOutcome::HandedOff);
        acceptor.await.expect("task").expect("accept");
        assert_eq!(lease.lock().await.controller(), Some(Controller::Human));
        assert!(!lease.lock().await.viewport_locked());
    }

    #[tokio::test]
    async fn takeover_timeout_checkpoints_and_the_run_continues() {
        let mut lease = lease();
        lease.acquire(Controller::Agent).expect("agent holds");
        let sinks = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&sinks);
        lease.set_checkpoint_sink(Box::new(move |mark| {
            assert_eq!(mark.reason, "handoff_timeout");
            counter.fetch_add(1, Ordering::SeqCst);
        }));

        // Nobody accepts; a real-but-tiny deadline keeps the test fast.
        lease
            .release(Controller::Agent)
            .expect("yield at handoff point");
        let outcome = lease
            .begin_takeover()
            .await_outcome(Duration::from_millis(80))
            .await;
        match outcome {
            HandoffOutcome::TimedOut(mark) => {
                assert_eq!(mark.reason, "handoff_timeout");
                assert_eq!(mark.session_id, *lease.session());
            }
            other => panic!("expected timeout, got {other:?}"),
        }
        assert_eq!(sinks.load(Ordering::SeqCst), 1, "checkpoint sink ran once");
        // Fallback: the agent re-acquires and the run continues.
        lease.acquire(Controller::Agent).expect("agent resumes");
        assert_eq!(lease.controller(), Some(Controller::Agent));
        assert!(lease.viewport_locked());
        // The pending request cleared, so a stale accept is refused.
        let stale = lease.accept_takeover().expect_err("request is gone");
        assert!(matches!(stale, ControlLeaseError::NoPendingRequest(_)));
    }

    #[tokio::test]
    async fn accept_without_pending_request_is_refused() {
        let mut lease = lease();
        let err = lease.accept_takeover().expect_err("nothing pending");
        assert!(matches!(err, ControlLeaseError::NoPendingRequest(_)));
    }

    // ---------- M4-04 (ADR-044 §2): scoped secondary observer ----------

    #[test]
    fn observer_is_concurrent_with_the_primary_lease() {
        // Invariant (a): the observer slot coexists with the primary.
        let mut lease = lease();
        lease
            .acquire(Controller::Agent)
            .expect("agent holds primary");
        lease
            .acquire_secondary(ObserverScope::checkout_interception())
            .expect("observer attaches WITHOUT releasing the agent");
        // The observer never appears as the controller; the viewport
        // lock is untouched (interception must not disturb driving).
        assert_eq!(lease.controller(), Some(Controller::Agent));
        assert!(lease.viewport_locked());
        assert_eq!(
            lease.observer_scope(),
            Some(&ObserverScope::checkout_interception())
        );
        // Invariant: exactly ONE observer per session.
        let dup = lease
            .acquire_secondary(ObserverScope::live_inspection())
            .expect_err("slot taken");
        assert!(matches!(dup, ControlLeaseError::ObserverSlotTaken));
        // Detach; the primary survives the observer leaving.
        lease.release_secondary().expect("detach");
        assert!(lease.observer_scope().is_none());
        assert_eq!(lease.controller(), Some(Controller::Agent));
        // Re-attach works after a clean detach.
        lease
            .acquire_secondary(ObserverScope::live_inspection())
            .expect("slot is free again");
    }

    #[test]
    fn observer_cannot_disturb_the_primary() {
        // Invariant (b): observer holds NO input rights and cannot
        // release/steal the primary lease.
        let mut held = lease();
        held.acquire(Controller::Agent).expect("agent");
        held.acquire_secondary(ObserverScope::checkout_interception())
            .expect("observer attached");
        // The observer is NOT a controller: the primary stays
        // exclusively held — nobody else can release or acquire it,
        // and the observer slot did NOT free the primary.
        let outsider = held
            .release(Controller::Human)
            .expect_err("only the holder releases");
        assert!(matches!(
            outsider,
            ControlLeaseError::Held(Controller::Agent)
        ));
        let steal = held
            .acquire(Controller::Human)
            .expect_err("primary still exclusive");
        assert!(matches!(steal, ControlLeaseError::Held(Controller::Agent)));
        assert_eq!(
            held.controller(),
            Some(Controller::Agent),
            "observer attached did not disturb"
        );
        // Detaching an absent observer is a typed error, not a panic.
        let mut clean = lease();
        let none = clean.release_secondary().expect_err("nothing attached");
        assert!(matches!(none, ControlLeaseError::ObserverNotHeld));
    }

    #[test]
    fn checkout_scope_is_explicit_and_fails_closed() {
        let scope = ObserverScope::checkout_interception();
        for ev in [
            "Fetch.requestPaused",
            "Network.requestWillBeSent",
            "Network.responseReceived",
        ] {
            assert!(scope.allows_event(ev), "{ev} must be allowed");
        }
        for ev in [
            "Input.insertText",
            "Input.dispatchMouseEvent",
            "Page.startScreencast",
            "Runtime.evaluate",
            "screencast.frames",
        ] {
            assert!(
                !scope.allows_event(ev),
                "{ev} must NOT be in a checkout scope"
            );
        }
        let live = ObserverScope::live_inspection();
        assert!(live.allows_event("screencast.frames"));
        assert!(
            !live.allows_event("Fetch.requestPaused"),
            "inspection scope is frame-only"
        );
        // Invariant (c): unknown events fail closed.
        assert!(!ObserverScope::from_events(&["a.b"]).allows_event("a.c"));
        assert!(scope.events().len() == 3);
    }

    #[tokio::test]
    async fn accept_while_agent_holds_is_refused_until_the_agent_yields() {
        let lease = Arc::new(tokio::sync::Mutex::new(lease()));
        lease
            .lock()
            .await
            .acquire(Controller::Agent)
            .expect("agent");

        let human = Arc::clone(&lease);
        let acceptor = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            let mut lease = human.lock().await;
            let early = lease.accept_takeover().expect_err("agent still holds");
            assert!(matches!(early, ControlLeaseError::Held(Controller::Agent)));
            lease.release(Controller::Agent).expect("agent yields");
            lease.accept_takeover().expect("now the human wins")
        });

        let waiter = lease.lock().await.begin_takeover();
        let outcome = waiter.await_outcome(Duration::from_secs(2)).await;
        assert_eq!(outcome, HandoffOutcome::HandedOff);
        acceptor.await.expect("task");
        assert_eq!(lease.lock().await.controller(), Some(Controller::Human));
    }
}
