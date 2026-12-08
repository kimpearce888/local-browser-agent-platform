//! M4-04 integration (ADR-044 §2/§3): the scoped secondary observer's
//! multiplexer subscription (scope-checked, frame-copy fan-out) and —
//! in the tls_relay suite — the end-to-end TLS + NSS story.

use browser_runtime::cdp::mock::spawn_mock_cdp;
use browser_runtime::cdp::multiplexer::ScreencastMultiplexer;
use browser_runtime::control_lease::{ControlLease, ControlLeaseError, Controller, ObserverScope};
use core_domain::LbapId;

/// The subscription contract against a REAL mock CDP gateway:
/// out-of-scope refused, in-scope allowed. The frame fan-out itself is
/// covered by the multiplexer's own suite.
#[tokio::test]
async fn secondary_subscription_is_scope_checked() {
    let mock = spawn_mock_cdp().await;
    let gateway = browser_runtime::cdp::gateway::CdpGateway::connect(&mock.url)
        .await
        .expect("gateway");
    let multiplexer = ScreencastMultiplexer::new(gateway.system_sender());
    // The checkout-interception scope covers THREE CDP events — NOT
    // screencast frames. Subscription must be REFUSED (typed).
    let checkout = ObserverScope::checkout_interception();
    let refused = multiplexer
        .subscribe_secondary(&checkout)
        .expect_err("frames out of scope");
    match refused {
        ControlLeaseError::EventOutOfScope(m) => assert_eq!(m, "screencast.frames"),
        other => panic!("expected EventOutOfScope, got {other:?}"),
    }
    // The live-inspection scope explicitly covers frames → allowed.
    let live = ObserverScope::live_inspection();
    multiplexer
        .subscribe_secondary(&live)
        .expect("frames in scope");
}

#[test]
fn observer_lease_and_capability_agree_on_read_only() {
    // The full concurrency story in one shape: agent holds primary,
    // observer attaches, the multiplexer subscription is scope-checked,
    // and NOTHING the observer does unlocks the viewport or frees the
    // primary slot.
    let mut lease = ControlLease::new(LbapId::generate());
    lease.acquire(Controller::Agent).expect("agent");
    lease
        .acquire_secondary(ObserverScope::checkout_interception())
        .expect("observer coexists");
    assert_eq!(lease.controller(), Some(Controller::Agent));
    assert!(lease.viewport_locked());
    assert!(!lease.human_input_allowed());
    lease.release_secondary().expect("detach");
    assert_eq!(
        lease.controller(),
        Some(Controller::Agent),
        "primary survived detach"
    );
    assert!(lease.viewport_locked());
}
