//! M4-06 benchmark (ADR-046 §3): the platform's HOT PATH measured on
//! the release hardware — the approval engine's digest (canonical JSON
//! then SHA-256) and the full checkout gate (policy.decide) over 100k
//! iterations each. The bench prints ops/sec and asserts floors, so a
//! pathological regression fails the gate instead of publishing a sad
//! number into the evidence.
//!

use std::time::Instant;

use policy_security::approvals::{action_digest, ActionKind, ApprovalPolicy, Decision};
use policy_security::payments::{gate_checkout, CheckoutIntent};

const ITERS: u32 = 100_000;

fn intent(amount_cents: u64) -> CheckoutIntent {
    CheckoutIntent {
        host: "shop.example".to_string(),
        amount_cents,
        currency: "usd".to_string(),
        session_id: "bench-cart-1".to_string(),
    }
}

// ADR-053: throughput floors are profile-calibrated regression
// guards that need an IDLE machine — a shared CI runner dips below
// them under load (observed 2026-12-08: 37k < 50k floor).
// `#[ignore]` keeps `cargo test --workspace` (PSD §5 gate 1)
// deterministic in CI; `packaging/release_gate.py` runs this suite
// EXPLICITLY via `-- --ignored` as its hot-path gate, on the
// operator's machine.
#[test]
#[ignore = "throughput floor needs an idle machine; run via release_gate.py / local battery (ADR-053)"]
fn approval_hot_path_throughput_is_reported_and_floored() {
    // (1) action_digest: canonical JSON + SHA-256 per call.
    let action = policy_security::approvals::AgentAction {
        kind: ActionKind::Payment,
        payload: serde_json::json!({
            "url": "https://shop.example/checkout",
            "amount_cents": 19999,
            "merchant": "ACME Store",
            "session_id": "bench-cart-1"
        }),
    };
    let start = Instant::now();
    let mut sink: u64 = 0;
    for _ in 0..ITERS {
        // Consume the digest so the optimizer cannot erase the work.
        sink = sink.wrapping_add(action_digest(ActionKind::Payment, &action.payload).len() as u64);
    }
    let digest_elapsed = start.elapsed();
    let digest_ops = (ITERS as f64) / digest_elapsed.as_secs_f64();
    println!(
        "BENCH action_digest: {} ops in {:.3?} -> {:.0} ops/sec",
        ITERS, digest_elapsed, digest_ops
    );
    assert!(sink > 0);
    // Floor: profile-calibrated regression guard, NOT a performance
    // claim. Release builds clear 100k ops/sec; debug builds run
    // ~70-80k (no inlining, checked arithmetic in deps). The floor is
    // halved under debug_assertions so both profiles guard regression.
    let floor = if cfg!(debug_assertions) {
        50_000.0
    } else {
        100_000.0
    };
    assert!(
        digest_ops > floor,
        "digest throughput collapsed: {digest_ops} < {floor}"
    );

    // (2) gate_checkout: full policy decision (domain + amount gates).
    let policy = ApprovalPolicy {
        max_auto_payment_cents: Some(2_000),
        allow_domains: vec!["shop.example".to_string()],
        always_require: vec![],
    };
    let intents: Vec<CheckoutIntent> = (0..64).map(|i| intent(100 + i as u64)).collect();
    let start = Instant::now();
    let mut autos: usize = 0;
    for i in 0..ITERS {
        if matches!(
            gate_checkout(&policy, &intents[(i % 64) as usize]),
            Decision::Auto
        ) {
            autos += 1;
        }
    }
    let gate_elapsed = start.elapsed();
    let gate_ops = (ITERS as f64) / gate_elapsed.as_secs_f64();
    println!(
        "BENCH gate_checkout: {} ops in {:.3?} -> {:.0} ops/sec ({} auto decisions)",
        ITERS, gate_elapsed, gate_ops, autos
    );
    assert_eq!(
        autos,
        (ITERS as usize),
        "64 intents all under threshold on-domain"
    );
    let gate_floor = if cfg!(debug_assertions) {
        50_000.0
    } else {
        100_000.0
    };
    assert!(
        gate_ops > gate_floor,
        "gate throughput collapsed: {gate_ops} < {gate_floor}"
    );
}
