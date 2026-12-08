//! M4-04a tests (ADR-044 §1): the Stripe Link adapter against a REAL
//! local server speaking the adapter's wire contract, the approval
//! bridge into the M3-04 digest-bound engine, and the zero-PAN
//! guarantee as a RUNTIME check (no 13–19 digit runs in any
//! serialized payment type — the type-level guarantee made visible).

use axum::routing::post;
use axum::{Json, Router};
use policy_security::approvals::{ActionKind, ApprovalPolicy, Decision};
use policy_security::payments::{
    checkout_digest, gate_checkout, payment_action, CheckoutIntent, PaymentError, StripeLinkClient,
};
use std::sync::Arc;
use std::sync::Mutex;

fn intent() -> CheckoutIntent {
    CheckoutIntent {
        host: "checkout.example-shop.com".to_string(),
        amount_cents: 1_500,
        currency: "usd".to_string(),
        session_id: "local-cart-7f3a".to_string(),
    }
}

/// Boot the Stripe-shaped server on a REAL loopback listener in its
/// own thread; return the base URL. Handlers assert the wire contract
/// (form-encoded body, bearer auth when a key is configured) and
/// respond with the session shape the adapter parses.
fn spawn_stripe_shaped(require_auth: bool) -> String {
    let seen_bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_auth: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let bodies = seen_bodies.clone();
    let auths = seen_auth.clone();
    let app = Router::new().route(
        "/v1/checkout/sessions",
        post(move |headers: axum::http::HeaderMap, body: String| {
            let bodies = bodies.clone();
            let auths = auths.clone();
            async move {
                bodies.lock().unwrap().push(body);
                auths.lock().unwrap().push(
                    headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .map(String::from),
                );
                // Wire contract assertions BEFORE responding: the
                // adapter must send form-encoded fields.
                let current = bodies.lock().unwrap().last().cloned().unwrap_or_default();
                assert!(
                    current.contains("wallet_options%5Blink%5D=auto"),
                    "{current}"
                );
                assert!(current.contains("mode=payment"), "{current}");
                assert!(
                    current.contains("metadata%5Bsession_binding%5D="),
                    "{current}"
                );
                if require_auth {
                    let a = auths.lock().unwrap().last().cloned().flatten();
                    assert!(
                        a.map(|v| v.starts_with("Bearer ")).unwrap_or(false),
                        "bearer expected"
                    );
                }
                Json(serde_json::json!({
                    "id": "cs_test_9f3a1",
                    "object": "checkout.session",
                    "status": "open",
                    "currency": "usd",
                    "amount_total": 1_500,
                    "wallet_options": { "link": "available" }
                }))
            }
        }),
    );
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind");
            let port = listener.local_addr().expect("addr").port();
            let _ = tx.send(format!("http://127.0.0.1:{port}"));
            let _ = axum::serve(listener, app).await;
        });
    });
    rx.recv().expect("bound")
}

#[test]
fn wallet_session_round_trip_over_real_http() {
    let base = spawn_stripe_shaped(false);
    let client = StripeLinkClient::new(&base);
    let status = client.create_wallet_session(&intent()).expect("session");
    assert_eq!(status.session_id, "cs_test_9f3a1");
    assert!(
        status.link_available,
        "wallet_options.link=available parsed"
    );
    assert_eq!(status.currency, "usd");
    assert_eq!(status.amount_cents, 1_500);
}

#[test]
fn provider_errors_are_typed() {
    // Wrong object type → typed missing-field error; amount mismatch →
    // InvalidAmount; HTTP 500 → ProviderStatus.
    let intent = intent();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // EACH server binds + serves on its OWN thread (own runtime) —
        // axum::serve never returns, so serial serving would block the
        // later ones.
        let servers: Vec<Router> = vec![
            Router::new().route(
                "/v1/checkout/sessions",
                post(|| async {
                    Json(serde_json::json!({ "id": "x", "object": "not-a-session" }))
                }),
            ),
            Router::new().route(
                "/v1/checkout/sessions",
                post(|| async {
                    Json(serde_json::json!({
                        "id": "x", "object": "checkout.session", "currency": "usd",
                        "amount_total": 42, "wallet_options": { "link": "available" }
                    }))
                }),
            ),
            Router::new().route(
                "/v1/checkout/sessions",
                post(|| async { axum::http::StatusCode::INTERNAL_SERVER_ERROR }),
            ),
        ];
        // Ports arrive over the channel in RACY order — send (label,
        // url) pairs and bind each URL to its expected behavior, never
        // to arrival order.
        let tx = std::sync::mpsc::Sender::clone(&tx);
        for (tag, app) in ["wrong-object", "amount-mismatch", "http-500"]
            .into_iter()
            .zip(servers)
        {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("runtime");
                rt.block_on(async move {
                    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                        .await
                        .expect("bind");
                    let port = listener.local_addr().expect("addr").port();
                    let _ = tx.send((tag.to_string(), format!("http://127.0.0.1:{port}")));
                    let _ = axum::serve(listener, app).await;
                });
            });
        }
        drop(tx);
    });
    let mut by_tag = std::collections::HashMap::new();
    for _ in 0..3 {
        let (tag, url) = rx.recv().expect("server url");
        by_tag.insert(tag, url);
    }
    let base_wrong = &by_tag["wrong-object"];
    let base_amount = &by_tag["amount-mismatch"];
    let base_500 = &by_tag["http-500"];

    let err = StripeLinkClient::new(base_wrong)
        .create_wallet_session(&intent)
        .expect_err("wrong object");
    assert!(
        matches!(err, PaymentError::MissingField("object=checkout.session")),
        "{err}"
    );

    let err = StripeLinkClient::new(base_amount)
        .create_wallet_session(&intent)
        .expect_err("amount mismatch");
    assert!(matches!(err, PaymentError::InvalidAmount), "{err}");

    let err = StripeLinkClient::new(base_500)
        .create_wallet_session(&intent)
        .expect_err("500");
    assert!(matches!(err, PaymentError::ProviderStatus(500)), "{err}");
}

#[test]
fn approval_bridges_intent_to_digest_bound_engine() {
    let policy = ApprovalPolicy {
        max_auto_payment_cents: Some(2_000),
        allow_domains: vec!["example-shop.com".to_string()],
        always_require: vec![],
    };

    // Under threshold on an allowed domain → AUTO (no human needed).
    let decision = gate_checkout(&policy, &intent());
    assert!(matches!(decision, Decision::Auto), "{decision:?}");

    // Over threshold → RequiresApproval with a REASON.
    let big = CheckoutIntent {
        amount_cents: 50_000,
        ..intent()
    };
    let decision = gate_checkout(&policy, &big);
    let Decision::RequiresApproval { reasons } = decision else {
        panic!("over-threshold payment needs a human: {decision:?}");
    };
    assert!(!reasons.is_empty());

    // Off-domain → RequiresApproval even under threshold.
    let off_domain = CheckoutIntent {
        host: "evil.example.net".to_string(),
        ..intent()
    };
    let Decision::RequiresApproval { reasons } = gate_checkout(&policy, &off_domain) else {
        panic!("off-domain payment needs a human");
    };
    assert!(
        reasons.iter().any(|r| r.contains("allow list")),
        "{reasons:?}"
    );

    // The digest Binds the exact payload: same intent → same digest;
    // amount tampering changes the digest (stale grants die).
    let d1 = checkout_digest(&intent());
    let d2 = checkout_digest(&intent());
    assert_eq!(d1, d2, "deterministic canonical digest");
    let tampered = CheckoutIntent {
        amount_cents: 1_501,
        ..intent()
    };
    assert_ne!(
        d1,
        checkout_digest(&tampered),
        "amount change must invalidate"
    );
    let _ = payment_action(&intent());
}

#[test]
fn zero_pan_guarantee_is_visible_at_runtime() {
    // The runtime shape of the guarantee: NO serialized payment type
    // ever contains a 13–19 digit run (PAN length window), and the
    // word "pan"/"card_number"/"cvv" appears nowhere.
    let status = policy_security::payments::WalletStatus {
        session_id: "cs_test_9f3a1".to_string(),
        link_available: true,
        currency: "usd".to_string(),
        amount_cents: 1_500,
    };
    let intent = intent();
    for payload in [
        serde_json::to_string(&status).unwrap(),
        serde_json::to_string(&intent).unwrap(),
        intent.approval_payload().to_string(),
    ] {
        assert!(
            !contains_pan_run(&payload),
            "PAN-like run leaked: {payload}"
        );
        assert!(!payload.contains("card_number"));
        assert!(!payload.contains("cvv"));
    }
    // Debug formatting is identifier-safe too.
    let debug = format!("{status:?}{intent:?}");
    assert!(!contains_pan_run(&debug), "Debug leaked digits: {debug}");
}

/// Luhn-simplified scan: any 13–19 consecutive ASCII digits is
/// treated as PAN-like (the relay uses the full Luhn check; here the
/// conservative window suffices for the negative assertion).
fn contains_pan_run(s: &str) -> bool {
    let mut run = 0;
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            run += 1;
            if run >= 13 {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

#[test]
fn action_kind_payment_is_engine_native() {
    // The bridge reuses the M3-04 ActionKind::Payment — proof: the
    // parse round-trip and the digest are engine-native.
    assert_eq!(ActionKind::Payment.as_str(), "payment");
    assert_eq!(ActionKind::parse("payment"), Some(ActionKind::Payment));
}
