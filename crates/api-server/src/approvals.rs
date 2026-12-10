//! Approval Engine endpoints (PSD §3.4 line 46 / M3-04, ADR-037).
//!
//! The wire contract mirrors the pure engine in policy-security:
//!
//! - `POST /api/v4/approvals` — a run submits the ACTION it wants to
//!   perform; the policy decides; a pending row + digest is stored (or
//!   the auto decision is stored for the audit trail and returned with
//!   `decision: "auto"`).
//! - `POST /api/v4/approvals/{id}/grant` / `/deny` — the human decides
//!   (pending rows only; a denial is terminal).
//! - `POST /api/v4/approvals/{id}/consume` — the run submits the action
//!   AGAIN at execution time. The submitted payload is RE-DIGESTED
//!   server-side and compared against the stored grant BEFORE the
//!   atomic consume. Any mutation (amount/merchant/URL/kind) fails with
//!   a digest-mismatch refusal; a second submit fails double-submit;
//!   both leave the row and its event trail intact for the audit.
//!
//! Every transition appends a run event, so the run log is the audit
//! trail — approvals are never a side channel.

use std::sync::Arc;

use axum::extract::{Path as AxumPath, Query as AxumQuery, State};
use axum::routing::post;
use axum::Router;
use serde_json::{json, Value};

use policy_security::approvals::{
    action_digest, verify_consume, ActionKind, AgentAction, ApprovalPolicy, Decision,
};
use storage::{ApprovalStore, EventStore, NewApproval};

use crate::queries::ControlPlaneState;
use crate::v4::{err, not_found, ok, parse_id, ApiResult};

fn bad_request_e(msg: &str) -> (axum::http::StatusCode, axum::response::Json<Value>) {
    (
        axum::http::StatusCode::BAD_REQUEST,
        axum::response::Json(json!({ "ok": false, "error": msg })),
    )
}

fn policy_of() -> ApprovalPolicy {
    // Policy comes from the control-plane config (deterministic); the
    // env override exists for operators who must raise/lower the
    // payment threshold without a rebuild. Absent env = config default.
    let mut policy = ApprovalPolicy::default();
    if let Ok(v) = std::env::var("LBAP_MAX_AUTO_PAYMENT_CENTS") {
        if let Ok(cents) = v.trim().parse::<u64>() {
            policy.max_auto_payment_cents = Some(cents);
        }
    }
    // The default allow list is EMPTY — every navigation is
    // human-approved until an operator widens the policy. Operators
    // set LBAP_APPROVAL_ALLOW_DOMAINS (comma-separated, suffix-anchored
    // entries) to widen it; M4-04's payment domain gate reads the SAME
    // list, so an auto-approvable payment must be under threshold AND
    // on-domain. The egress flag does not change the approval posture
    // (defense in depth: egress gating and human approval are
    // independent layers).
    if let Ok(v) = std::env::var("LBAP_APPROVAL_ALLOW_DOMAINS") {
        policy.allow_domains = v
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
    }
    policy
}

fn parse_action(
    body: &Value,
) -> Result<AgentAction, (axum::http::StatusCode, axum::response::Json<Value>)> {
    let kind_raw = body["actionKind"].as_str().unwrap_or("");
    let kind = ActionKind::parse(kind_raw).ok_or_else(|| {
        bad_request_e(&format!(
            "actionKind must be navigate|form_submit|payment|download, got {kind_raw:?}"
        ))
    })?;
    let payload = body["payload"].clone();
    if !payload.is_object() {
        return Err(bad_request_e(
            "payload must be a JSON object (the digest covers exactly this object)",
        ));
    }
    Ok(AgentAction { kind, payload })
}

/// POST /api/v4/approvals — evaluate policy and open an approval request.
async fn create_request(
    State(state): State<Arc<ControlPlaneState>>,
    body: axum::Json<Value>,
) -> ApiResult {
    let body = body.0;
    let action = parse_action(&body)?;
    let run_raw = body["runId"].as_str().unwrap_or("").trim().to_string();
    if run_raw.is_empty() {
        return Err(bad_request_e(
            "runId is required (approvals are run-scoped audit material)",
        ));
    }
    let run_id = parse_id(&run_raw)?;
    let session_id = body["sessionId"].as_str();

    let policy = policy_of();
    let decision = policy.decide(&action);
    let digest = action_digest(action.kind, &action.payload);

    let id = format!("apr-{}", uuid::Uuid::now_v7());
    let reasons: Vec<String> = match &decision {
        Decision::Auto => vec![],
        Decision::RequiresApproval { reasons } => reasons.clone(),
    };
    let status = match &decision {
        Decision::Auto => "auto",
        Decision::RequiresApproval { .. } => "pending",
    };

    // Persist FIRST (audit trail), then the event (same facts).
    let payload_json = serde_json::to_string(&action.payload)
        .map_err(|e| bad_request_e(&format!("payload serialization: {e}")))?;
    let reasons_json = serde_json::to_string(&reasons)
        .map_err(|e| bad_request_e(&format!("reasons serialization: {e}")))?;
    let row = ApprovalStore::create(
        &state.db,
        NewApproval {
            id: &id,
            run_id: &run_id.to_string(),
            session_id,
            action_kind: action.kind.as_str(),
            action_digest: &digest,
            payload_json: &payload_json,
            reasons_json: &reasons_json,
            status,
        },
    )
    .map_err(err)?;

    let event_kind = match &decision {
        Decision::Auto => core_domain::EventKind::RunApprovalConsumed,
        Decision::RequiresApproval { .. } => core_domain::EventKind::RunApprovalRequested,
    };
    let _ = EventStore::append_for_run(
        &state.db,
        run_id,
        event_kind,
        json!({
            "approvalId": row.id,
            "actionKind": action.kind.as_str(),
            "digest": digest,
            "decision": match &decision {
                Decision::Auto => "auto",
                Decision::RequiresApproval { .. } => "requires_approval",
            },
        }),
    );

    ok(json!({
        "ok": true,
        "approvalId": row.id,
        "digest": digest,
        "decision": match &decision {
            Decision::Auto => "auto",
            Decision::RequiresApproval { .. } => "requires_approval",
        },
        "reasons": reasons,
        "status": row.status,
    }))
}

async fn list_for_run(
    State(state): State<Arc<ControlPlaneState>>,
    AxumQuery(params): AxumQuery<std::collections::HashMap<String, String>>,
) -> ApiResult {
    let run_raw = params.get("runId").cloned().unwrap_or_default();
    if run_raw.is_empty() {
        return Err(bad_request_e("runId query parameter is required"));
    }
    let run_id = parse_id(&run_raw)?;
    let rows = ApprovalStore::list_for_run(&state.db, &run_id.to_string()).map_err(err)?;
    ok(json!({ "ok": true, "approvals": rows }))
}

/// Shared decide handler (grant/deny), pending rows only.
async fn decide_endpoint(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(id): AxumPath<String>,
    axum::Json(decision): axum::Json<Value>,
) -> ApiResult {
    let grant = decision["grant"]
        .as_bool()
        .ok_or_else(|| bad_request_e("body must be {\"grant\": true|false}"))?;
    let row = ApprovalStore::get(&state.db, &id)
        .map_err(err)?
        .ok_or_else(|| not_found("approval"))?;
    let moved = ApprovalStore::decide(&state.db, &id, grant).map_err(err)?;
    if !moved {
        return Err((
            axum::http::StatusCode::CONFLICT,
            axum::response::Json(json!({
                "ok": false,
                "error": format!("approval '{}' is not pending (status {:?}) — a decision is terminal", id, row.status),
            })),
        ));
    }
    let run_id = parse_id(&row.run_id)?;
    let _ = EventStore::append_for_run(
        &state.db,
        run_id,
        if grant {
            core_domain::EventKind::RunApprovalGranted
        } else {
            core_domain::EventKind::RunApprovalDenied
        },
        json!({ "approvalId": id, "actionKind": row.action_kind, "digest": row.action_digest }),
    );
    ok(json!({ "ok": true, "approvalId": id, "status": if grant { "granted" } else { "denied" } }))
}

/// POST /api/v4/approvals/{id}/consume — the atomic, digest-checked
/// transition. The payload is re-digested server-side from the SUBMITTED
/// body: a grant cannot be transplanted onto a different action.
async fn consume_endpoint(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(id): AxumPath<String>,
    body: axum::Json<Value>,
) -> ApiResult {
    let body = body.0;
    let action = parse_action(&body)?;
    let submitted_digest = action_digest(action.kind, &action.payload);

    let row = ApprovalStore::get(&state.db, &id)
        .map_err(err)?
        .ok_or_else(|| not_found("approval"))?;

    // Pure verification first — the error text says exactly why.
    if let Err(e) = verify_consume(&row.action_digest, &row.status, &submitted_digest) {
        // Append the refusal to the audit trail too (tamper attempts
        // are exactly what the trail is FOR).
        if let Ok(run_id) = parse_id(&row.run_id) {
            let _ = EventStore::append_for_run(
                &state.db,
                run_id,
                core_domain::EventKind::RunApprovalDenied,
                json!({
                    "approvalId": id,
                    "refused": true,
                    "reason": e.to_string(),
                    "refusalKind": match e {
                        policy_security::approvals::ConsumeError::DigestMismatch => "digest_mismatch",
                        policy_security::approvals::ConsumeError::AlreadyConsumed => "double_submit",
                        policy_security::approvals::ConsumeError::Denied => "denied",
                        policy_security::approvals::ConsumeError::NotGranted => "not_granted",
                    },
                    "submittedDigest": submitted_digest,
                }),
            );
        }
        return Err((
            axum::http::StatusCode::CONFLICT,
            axum::response::Json(json!({
                "ok": false,
                "error": e.to_string(),
                "refusalKind": match e {
                    policy_security::approvals::ConsumeError::DigestMismatch => "digest_mismatch",
                    policy_security::approvals::ConsumeError::AlreadyConsumed => "double_submit",
                    policy_security::approvals::ConsumeError::Denied => "denied",
                    policy_security::approvals::ConsumeError::NotGranted => "not_granted",
                },
            })),
        ));
    }

    // The atomic transition: exactly one consumer wins.
    let outcome = ApprovalStore::consume(&state.db, &id).map_err(err)?;
    if !outcome.consumed {
        // Lost a race with a concurrent consumer.
        return Err((
            axum::http::StatusCode::CONFLICT,
            axum::response::Json(json!({
                "ok": false,
                "error": "approval already consumed by a concurrent request (double-submit refused)",
                "refusalKind": "double_submit",
            })),
        ));
    }
    // M7-06 (ADR-061): fan the consumption out to the webhook pipeline.
    crate::webhooks::emit_event(
        &state,
        "approval.consumed",
        json!({
            "approvalId": id,
            "actionKind": row.action_kind,
            "outcome": if outcome.consumed { "consumed" } else { "unknown" },
        }),
    );
    if let Ok(run_id) = parse_id(&row.run_id) {
        let _ = EventStore::append_for_run(
            &state.db,
            run_id,
            core_domain::EventKind::RunApprovalConsumed,
            json!({ "approvalId": id, "actionKind": row.action_kind, "digest": row.action_digest }),
        );
    }
    ok(json!({
        "ok": true,
        "approvalId": id,
        "consumed": true,
        "digest": row.action_digest,
    }))
}

pub fn router() -> Router<Arc<ControlPlaneState>> {
    Router::new()
        .route("/api/v4/approvals", post(create_request).get(list_for_run))
        .route(
            "/api/v4/approvals/{id}/grant",
            post(|state, path| async move {
                decide_endpoint(state, path, axum::Json(json!({"grant": true}))).await
            }),
        )
        .route(
            "/api/v4/approvals/{id}/deny",
            post(|state, path| async move {
                decide_endpoint(state, path, axum::Json(json!({"grant": false}))).await
            }),
        )
        .route("/api/v4/approvals/{id}/consume", post(consume_endpoint))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Arc as StdArc;

    /// ADR-054: `policy_of()` reads PROCESS-GLOBAL env vars, and cargo
    /// runs the tests of one module on parallel threads. The env-widening
    /// test's `set_var`/`remove_var` window must therefore be mutually
    /// exclusive with every test that asserts the DEFAULT policy
    /// posture — otherwise a concurrent read can observe
    /// LBAP_MAX_AUTO_PAYMENT_CENTS=1000000 and flip an over-threshold
    /// payment to `auto` (the exact flake the CI run of 2026-12-08 hit).
    /// Each lock holder spans its WHOLE test: env is guaranteed default
    /// whenever the other test runs. tokio's async-aware Mutex: the
    /// guard is held across awaits (clippy forbids the std one there,
    /// and on a single-thread runtime a std guard would deadlock).
    static ENV_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    use crate::queries::ControlPlaneState;
    use crate::v4b::BrowserRuntimeState;

    fn state() -> (StdArc<ControlPlaneState>, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tmpdir");
        let db = storage::Db::open(&dir.path().join("approvals-test.db")).expect("db");
        let config = crate::queries::ControlPlaneConfig {
            data_root: dir.path().to_path_buf(),
            browsers_cache_root: dir.path().join("browsers-cache"),
            chromium_path: Some(dir.path().join("chromium-missing")),
            worker_dir: Some(dir.path().join("host_worker")),
            uv: Some(dir.path().join("uv-stub")),
            lm_studio_url: "http://127.0.0.1:9".to_string(),
            ollama_url: "http://127.0.0.1:9".to_string(),
            browser_session_timeout_secs: 3_600,
            share_ttl_secs: 86_400,
            captcha_solver_url: None,
            sandbox_mode: policy_security::SandboxMode::TrustedHost,
            egress_proxy_enabled: false,
        };
        (
            StdArc::new(ControlPlaneState {
                auth: crate::auth::AuthConfig::off(),
                api_key: Default::default(),
                db: StdArc::new(db),
                browser_rt: BrowserRuntimeState::from_config(&config),
                config,
                meta: crate::ServerMeta::current(),
                secrets: Default::default(),
                step_runner: None,
                task_runner: None,
                slot_scheduler: Default::default(),
            }),
            dir,
        )
    }

    #[tokio::test]
    async fn grant_consume_flow_is_digest_bound_and_single_use() {
        let _env = ENV_SERIAL.lock().await;
        let (state, _dir) = state();
        let run = core_domain::LbapId::generate();

        // 1) Payment over threshold → pending approval.
        let res = create_request(
            State(state.clone()),
            axum::Json(json!({
                "runId": run.to_string(),
                "actionKind": "payment",
                "payload": {"amount_cents": 19999, "merchant": "ACME", "url": "https://pay.acme.example/co"},
            })),
        )
        .await
        .expect("request");
        let v = res.0;
        assert_eq!(v["decision"], "requires_approval", "{v}");
        let id = v["approvalId"].as_str().expect("id").to_string();
        let digest = v["digest"].as_str().expect("digest").to_string();

        // 2) Consume while pending → refused (not_granted).
        let res = consume_endpoint(
            State(state.clone()),
            AxumPath(id.clone()),
            axum::Json(json!({
                "actionKind": "payment",
                "payload": {"amount_cents": 19999, "merchant": "ACME", "url": "https://pay.acme.example/co"},
            })),
        )
        .await;
        let (_, rej) = res.expect_err("pending not consumable");
        assert_eq!(rej.0["refusalKind"], "not_granted", "{}", rej.0);

        // 3) Grant → consume with a TAMPERED amount → digest_mismatch,
        //    and the row stays granted (no state was consumed).
        let granted = decide_endpoint(
            State(state.clone()),
            AxumPath(id.clone()),
            axum::Json(json!({"grant": true})),
        )
        .await
        .expect("grant");
        assert_eq!(granted.0["status"], "granted");
        let res = consume_endpoint(
            State(state.clone()),
            AxumPath(id.clone()),
            axum::Json(json!({
                "actionKind": "payment",
                "payload": {"amount_cents": 999, "merchant": "ACME", "url": "https://pay.acme.example/co"},
            })),
        )
        .await;
        let (_, rej) = res.expect_err("tampered payload refused");
        assert_eq!(rej.0["refusalKind"], "digest_mismatch", "{}", rej.0);
        let row = ApprovalStore::get(&state.db, &id)
            .expect("row")
            .expect("row");
        assert_eq!(row.status, "granted", "tamper attempt must not consume");

        // 4) Honest payload → consumed once; second submit → double_submit.
        let res = consume_endpoint(
            State(state.clone()),
            AxumPath(id.clone()),
            axum::Json(json!({
                "actionKind": "payment",
                "payload": {"amount_cents": 19999, "merchant": "ACME", "url": "https://pay.acme.example/co"},
            })),
        )
        .await
        .expect("consume");
        assert_eq!(res.0["consumed"], true);
        let res = consume_endpoint(
            State(state.clone()),
            AxumPath(id.clone()),
            axum::Json(json!({
                "actionKind": "payment",
                "payload": {"amount_cents": 19999, "merchant": "ACME", "url": "https://pay.acme.example/co"},
            })),
        )
        .await;
        let (_, rej) = res.expect_err("replay refused");
        assert_eq!(rej.0["refusalKind"], "double_submit", "{}", rej.0);

        // 5) The audit trail carries every transition.
        let rows = ApprovalStore::list_for_run(&state.db, &run.to_string()).expect("rows");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status, "consumed");
        assert_eq!(digest, rows[0].action_digest);
        let events = EventStore::list_for_run(&state.db, run).expect("events");
        let kinds: Vec<String> = events.iter().map(|e| format!("{:?}", e.kind)).collect();
        assert!(
            kinds.iter().any(|k| k.contains("ApprovalRequested")),
            "{kinds:?}"
        );
        assert!(
            kinds.iter().any(|k| k.contains("ApprovalGranted")),
            "{kinds:?}"
        );
        assert!(
            kinds.iter().any(|k| k.contains("ApprovalConsumed")),
            "{kinds:?}"
        );
        // The tamper attempt was logged as a refusal event.
        let event_payloads = events
            .iter()
            .map(|e| serde_json::to_string(&e.payload_json).unwrap_or_default())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            event_payloads.contains("digest_mismatch"),
            "tamper refusal must be in the trail"
        );
    }

    #[tokio::test]
    async fn auto_decisions_are_recorded_without_blocking() {
        let (state, _dir) = state();
        let run = core_domain::LbapId::generate();
        let res = create_request(
            State(state.clone()),
            axum::Json(json!({
                "runId": run.to_string(),
                "actionKind": "navigate",
                "payload": {"url": "https://about.acme.example/x"},
            })),
        )
        .await
        .expect("request");
        // egress_proxy_enabled=false → allow list empty → wait: the
        // default policy has NO allow domains, so navigation is
        // requires_approval. Assert honestly:
        assert_eq!(res.0["decision"], "requires_approval", "{}", res.0);
        // With an env threshold and an explicit allow list we can flip
        // kinds to auto — the auto path is exercised via payments.
        // M4-04 (ADR-044 §1): payments ALSO need the target on the
        // domain allow list, so the auto case carries an https URL AND
        // the operator widens the list via the env surface.
        let _env = ENV_SERIAL.lock().await;
        std::env::set_var("LBAP_MAX_AUTO_PAYMENT_CENTS", "1000000");
        std::env::set_var("LBAP_APPROVAL_ALLOW_DOMAINS", "acme.example");
        let res = create_request(
            State(state.clone()),
            axum::Json(json!({
                "runId": run.to_string(),
                "actionKind": "payment",
                "payload": {
                    "amount_cents": 50,
                    "merchant": "ACME",
                    "url": "https://about.acme.example/checkout",
                },
            })),
        )
        .await
        .expect("request");
        assert_eq!(res.0["decision"], "auto", "{}", res.0);
        std::env::remove_var("LBAP_MAX_AUTO_PAYMENT_CENTS");
        std::env::remove_var("LBAP_APPROVAL_ALLOW_DOMAINS");
        let rows = ApprovalStore::list_for_run(&state.db, &run.to_string()).expect("rows");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].status, "auto");
    }
}
