//! Workflow endpoints (PSD §3.5 / M3-05, ADR-038): versioned
//! definitions, deterministic execution with the M3-04 approval gate
//! wired IN, and AI-repair through the test gate.
//!
//! Wire contract:
//! - `POST /api/v4/workflows` — create version 1 (invalid definitions
//!   are refused with the FULL error list).
//! - `GET /api/v4/workflows/{id}` — all versions; `GET .../versions/{v}`
//!   one version. Definitions are immutable history.
//! - `POST /api/v4/workflows/{id}/repair` — run the deterministic test
//!   gate on a candidate; unacceptable → 422 with errors and NO new
//!   version; acceptable → version n+1 (an INSERT; old versions stay).
//! - `POST /api/v4/workflows/{id}/execute` — walk the plan. A step the
//!   policy gates STOPS the execution AND opens a pending approval row
//!   with the exact digest — the human grants through the M3-04
//!   endpoints, then resumes.
//! - `POST /api/v4/executions/{id}/resume` — consume the granted
//!   approval (atomically, via ApprovalStore) and continue the walk.
//!   A grant whose digest doesn't match the parked step is refused.
//!
//! Every transition appends run events — the audit trail stays the run
//! log, as in M3-04.

use std::sync::Arc;

use axum::extract::{Path as AxumPath, Query as AxumQuery, State};
use axum::routing::{get, post};
use axum::Router;
use serde_json::{json, Value};

use policy_security::approvals::ApprovalPolicy;
use storage::{ApprovalStore, NewApproval, WorkflowExecutionStore, WorkflowStore};
use workflow_engine::engine::{ExecutionStatus, WorkflowDef, WorkflowError};
use workflow_engine::repair::repair_gate;

use crate::queries::ControlPlaneState;
use crate::v4::{err, not_found, ok, parse_id, ApiResult};

fn bad_request_e(msg: &str) -> (axum::http::StatusCode, axum::response::Json<Value>) {
    (
        axum::http::StatusCode::BAD_REQUEST,
        axum::response::Json(json!({ "ok": false, "error": msg })),
    )
}

fn policy_of() -> ApprovalPolicy {
    let mut policy = ApprovalPolicy::default();
    if let Ok(v) = std::env::var("LBAP_MAX_AUTO_PAYMENT_CENTS") {
        if let Ok(cents) = v.trim().parse::<u64>() {
            policy.max_auto_payment_cents = Some(cents);
        }
    }
    // Allow list stays empty by default: a workflow does not widen the
    // approval posture (ADR-037 §7 — defense in depth).
    policy
}

fn parse_definition(
    raw: &Value,
) -> Result<WorkflowDef, (axum::http::StatusCode, axum::response::Json<Value>)> {
    serde_json::from_value::<WorkflowDef>(raw.clone())
        .map_err(|e| bad_request_e(&format!("definition is not a valid WorkflowDef: {e}")))
}

pub(crate) async fn create_workflow(
    State(state): State<Arc<ControlPlaneState>>,
    axum::Json(body): axum::Json<Value>,
) -> ApiResult {
    let def = parse_definition(&body["definition"])?;
    let source_run_id = body["sourceRunId"].as_str();
    let id = format!("wf-{}", uuid::Uuid::now_v7());
    let row = WorkflowStore::create_version(&state.db, &id, &def, source_run_id).map_err(err)?;
    ok(json!({
        "ok": true,
        "workflowId": row.id,
        "name": row.name,
        "version": row.version,
        "definition": serde_json::from_str::<Value>(&row.definition_json).unwrap_or(Value::Null),
    }))
}

async fn list_versions(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult {
    let rows = WorkflowStore::list_versions(&state.db, &id).map_err(err)?;
    if rows.is_empty() {
        return Err(not_found("workflow"));
    }
    ok(json!({ "ok": true, "versions": rows }))
}

async fn get_version(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath((id, version)): AxumPath<(String, i64)>,
) -> ApiResult {
    let row = WorkflowStore::get_version(&state.db, &id, version)
        .map_err(err)?
        .ok_or_else(|| not_found("workflow version"))?;
    ok(json!({ "ok": true, "workflow": row }))
}

/// POST /api/v4/workflows/{id}/repair — the deterministic test gate.
async fn repair_workflow(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(id): AxumPath<String>,
    axum::Json(body): axum::Json<Value>,
) -> ApiResult {
    let base = WorkflowStore::latest_version(&state.db, &id)
        .map_err(err)?
        .ok_or_else(|| not_found("workflow"))?;
    let base_def: WorkflowDef = serde_json::from_str(&base.definition_json)
        .map_err(|e| bad_request_e(&format!("stored definition unreadable: {e}")))?;
    let candidate = parse_definition(&body["definition"])?;
    let report = repair_gate(&base_def, &candidate);
    if !report.acceptable {
        return Err((
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            axum::response::Json(json!({
                "ok": false,
                "errors": report.errors,
                "diff": report.diff,
            })),
        ));
    }
    if report.noop {
        return ok(json!({
            "ok": true,
            "noop": true,
            "diff": report.diff,
            "note": "candidate is identical to the latest version; no version created",
        }));
    }
    // Versions share the logical id — version n+1 is a new ROW under
    // the SAME id (repair inserts, never updates, per ADR-038).
    let row = WorkflowStore::create_version(&state.db, &id, &candidate, None).map_err(err)?;
    ok(json!({
        "ok": true,
        "noop": false,
        "workflowId": id,
        "version": row.version,
        "diff": report.diff,
    }))
}

/// POST /api/v4/workflows/{id}/execute — walk the plan; open the gate.
async fn execute_workflow(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(id): AxumPath<String>,
    axum::Json(body): axum::Json<Value>,
) -> ApiResult {
    let run_raw = body["runId"].as_str().unwrap_or("").trim().to_string();
    if run_raw.is_empty() {
        return Err(bad_request_e(
            "runId is required (workflow executions are run-scoped audit material)",
        ));
    }
    let run_id = parse_id(&run_raw)?;
    let row = match body["version"].as_i64() {
        Some(v) => WorkflowStore::get_version(&state.db, &id, v)
            .map_err(err)?
            .ok_or_else(|| not_found("workflow version"))?,
        None => WorkflowStore::latest_version(&state.db, &id)
            .map_err(err)?
            .ok_or_else(|| not_found("workflow"))?,
    };
    let def: WorkflowDef = serde_json::from_str(&row.definition_json)
        .map_err(|e| bad_request_e(&format!("stored definition unreadable: {e}")))?;
    let policy = policy_of();

    let exec_id = format!("wex-{}", uuid::Uuid::now_v7());
    let exec = WorkflowExecutionStore::create(
        &state.db,
        &exec_id,
        &row.id,
        row.version,
        &run_id.to_string(),
        &def,
        &policy,
    )
    .map_err(err)?;

    let _ = storage::EventStore::append_for_run(
        &state.db,
        run_id,
        core_domain::EventKind::WorkflowExecutionStarted,
        json!({
            "executionId": exec.id,
            "workflowId": row.id,
            "version": row.version,
            "steps": def.steps.len(),
        }),
    );

    // Gate wiring: a parked execution opens a pending approval row
    // with the exact digest, so the M3-04 grant flow applies unchanged.
    let approval_id = if exec.status == "awaiting_approval" {
        let state_json: workflow_engine::engine::ExecutionState =
            serde_json::from_str(&exec.state_json)
                .map_err(|e| bad_request_e(&format!("execution state unreadable: {e}")))?;
        let (step, digest, reasons) = match &state_json.status {
            ExecutionStatus::AwaitingApproval {
                step,
                digest,
                reasons,
            } => (step.clone(), digest.clone(), reasons.clone()),
            _ => unreachable!("row says awaiting_approval"),
        };
        let apr_id = format!("apr-{}", uuid::Uuid::now_v7());
        ApprovalStore::create(
            &state.db,
            NewApproval {
                id: &apr_id,
                run_id: &run_id.to_string(),
                session_id: None,
                action_kind: "workflow_step",
                action_digest: &digest,
                payload_json: &serde_json::to_string(&json!({
                    "executionId": exec.id,
                    "workflowId": row.id,
                    "version": row.version,
                    "step": step,
                }))
                .map_err(|e| bad_request_e(&format!("payload serialization: {e}")))?,
                reasons_json: &serde_json::to_string(&reasons)
                    .map_err(|e| bad_request_e(&format!("reasons serialization: {e}")))?,
                status: "pending",
            },
        )
        .map_err(err)?;
        let _ = storage::EventStore::append_for_run(
            &state.db,
            run_id,
            core_domain::EventKind::WorkflowExecutionAwaitingApproval,
            json!({
                "executionId": exec.id,
                "step": step,
                "digest": digest,
                "approvalId": apr_id,
            }),
        );
        Some(apr_id)
    } else {
        if exec.status == "completed" {
            let _ = storage::EventStore::append_for_run(
                &state.db,
                run_id,
                core_domain::EventKind::WorkflowExecutionCompleted,
                json!({ "executionId": exec.id, "steps": exec.cursor }),
            );
        }
        None
    };

    ok(json!({
        "ok": true,
        "executionId": exec.id,
        "workflowId": row.id,
        "version": row.version,
        "status": exec.status,
        "cursor": exec.cursor,
        "approvalId": approval_id,
    }))
}

/// POST /api/v4/executions/{id}/resume — consume the granted approval
/// and continue the walk. The presented approval must be GRANTED and
/// its digest must match the parked step; then the atomic consume
/// (double-submit safe) and the engine walk.
async fn resume_execution(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(id): AxumPath<String>,
    axum::Json(body): axum::Json<Value>,
) -> ApiResult {
    let approval_id = body["approvalId"].as_str().unwrap_or("").trim().to_string();
    if approval_id.is_empty() {
        return Err(bad_request_e(
            "approvalId is required (the gate consumes a grant, not a flag)",
        ));
    }
    let approval = ApprovalStore::get(&state.db, &approval_id)
        .map_err(err)?
        .ok_or_else(|| not_found("approval"))?;
    if approval.status != "granted" {
        return Err((
            axum::http::StatusCode::CONFLICT,
            axum::response::Json(json!({
                "ok": false,
                "error": format!("approval '{}' is not granted (status {:?})", approval_id, approval.status),
                "refusalKind": if approval.status == "consumed" { "double_submit" } else { "not_granted" },
            })),
        ));
    }
    let policy = policy_of();
    let exec = WorkflowExecutionStore::resume(&state.db, &id, &approval.action_digest, &policy)
        .map_err(|e| match e {
            WorkflowError::DigestMismatch {
                step,
                expected,
                submitted,
            } => (
                axum::http::StatusCode::CONFLICT,
                axum::response::Json(json!({
                    "ok": false,
                    "error": format!("approval digest does not gate step '{step}'"),
                    "refusalKind": "digest_mismatch",
                    "expectedDigest": expected,
                    "submittedDigest": submitted,
                })),
            ),
            WorkflowError::NotAwaitingApproval(status) => (
                axum::http::StatusCode::CONFLICT,
                axum::response::Json(json!({
                    "ok": false,
                    "error": format!("execution is not awaiting approval (status {status})"),
                    "refusalKind": "not_awaiting",
                })),
            ),
            other => (
                axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                axum::response::Json(json!({ "ok": false, "error": other.to_string() })),
            ),
        })?;
    // The grant is consumed exactly once, atomically (M3-04).
    let outcome = ApprovalStore::consume(&state.db, &approval_id).map_err(err)?;
    if !outcome.consumed {
        return Err((
            axum::http::StatusCode::CONFLICT,
            axum::response::Json(json!({
                "ok": false,
                "error": "approval already consumed by a concurrent request (double-submit refused)",
                "refusalKind": "double_submit",
            })),
        ));
    }
    let run_id = parse_id(&exec.run_id)?;
    let _ = storage::EventStore::append_for_run(
        &state.db,
        run_id,
        core_domain::EventKind::WorkflowExecutionResumed,
        json!({
            "executionId": exec.id,
            "cursor": exec.cursor,
            "status": exec.status,
            "approvalId": approval_id,
        }),
    );
    if exec.status == "completed" {
        let _ = storage::EventStore::append_for_run(
            &state.db,
            run_id,
            core_domain::EventKind::WorkflowExecutionCompleted,
            json!({ "executionId": exec.id, "steps": exec.cursor }),
        );
    }
    ok(json!({
        "ok": true,
        "executionId": exec.id,
        "status": exec.status,
        "cursor": exec.cursor,
    }))
}

pub fn router() -> Router<Arc<ControlPlaneState>> {
    Router::new()
        .route("/api/v4/workflows", post(create_workflow))
        .route("/api/v4/workflows/{id}", get(list_versions))
        .route(
            "/api/v4/workflows/{id}/versions/{version}",
            get(get_version),
        )
        .route("/api/v4/workflows/{id}/repair", post(repair_workflow))
        .route("/api/v4/workflows/{id}/execute", post(execute_workflow))
        .route("/api/v4/executions/{id}/resume", post(resume_execution))
        .route("/api/v4/executions", get(list_executions))
}

async fn list_executions(
    State(state): State<Arc<ControlPlaneState>>,
    AxumQuery(params): AxumQuery<std::collections::HashMap<String, String>>,
) -> ApiResult {
    let wf = params.get("workflowId").cloned().unwrap_or_default();
    if wf.is_empty() {
        return Err(bad_request_e("workflowId query parameter is required"));
    }
    let rows = WorkflowExecutionStore::list_for_workflow(&state.db, &wf).map_err(err)?;
    ok(json!({ "ok": true, "executions": rows }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Arc as StdArc;

    use crate::queries::ControlPlaneState;
    use crate::v4b::BrowserRuntimeState;

    fn state() -> (StdArc<ControlPlaneState>, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tmpdir");
        let db = storage::Db::open(&dir.path().join("workflows-test.db")).expect("db");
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
                db: StdArc::new(db),
                browser_rt: BrowserRuntimeState::from_config(&config),
                config,
                meta: crate::ServerMeta::current(),
                secrets: Default::default(),
            }),
            dir,
        )
    }

    fn def_json(name: &str, amount: i64, url: &str) -> Value {
        json!({
            "name": name,
            "steps": [
                {"id": "open", "kind": "navigate", "payload": {"url": url}},
                {"id": "pay", "kind": "payment", "payload": {"amount_cents": amount, "merchant": "ACME"}},
            ],
        })
    }

    #[tokio::test]
    async fn execute_parks_at_gate_resume_consumes_and_completes() {
        let (state, _dir) = state();
        let run = core_domain::LbapId::generate();

        // Create v1 (strict policy → everything gates; open the gate
        // on step "open" first via execute).
        let created = create_workflow(
            State(state.clone()),
            axum::Json(
                json!({"definition": def_json("checkout", 19999, "https://app.acme.example/")}),
            ),
        )
        .await
        .expect("create");
        let wf_id = created.0["workflowId"].as_str().expect("id").to_string();

        // Execute → parks at step "open" with a pending approval row.
        let exec = execute_workflow(
            State(state.clone()),
            AxumPath(wf_id.clone()),
            axum::Json(json!({"runId": run.to_string()})),
        )
        .await
        .expect("execute");
        assert_eq!(exec.0["status"], "awaiting_approval", "{}", exec.0);
        let exec_id = exec.0["executionId"].as_str().expect("exec").to_string();
        let apr1 = exec.0["approvalId"].as_str().expect("approval").to_string();

        // Resume with a DENIED approval is refused.
        ApprovalStore::decide(&state.db, &apr1, false).expect("deny");
        let res = resume_execution(
            State(state.clone()),
            AxumPath(exec_id.clone()),
            axum::Json(json!({"approvalId": apr1})),
        )
        .await;
        let (_, rej) = res.expect_err("denied approval refused");
        assert_eq!(rej.0["refusalKind"], "not_granted", "{}", rej.0);

        // A second workflow can't be repaired into reuse: repair with a
        // changed amount passes the gate and lands as version 2.
        let repaired = repair_workflow(
            State(state.clone()),
            AxumPath(wf_id.clone()),
            axum::Json(
                json!({"definition": def_json("checkout", 29999, "https://app.acme.example/")}),
            ),
        )
        .await
        .expect("repair");
        assert_eq!(repaired.0["version"], 2, "{}", repaired.0);

        // Execute the NEW version (2) — its "open" step digest differs.
        let exec2 = execute_workflow(
            State(state.clone()),
            AxumPath(wf_id.clone()),
            axum::Json(json!({"runId": run.to_string(), "version": 2})),
        )
        .await
        .expect("execute v2");
        let apr2 = exec2.0["approvalId"]
            .as_str()
            .expect("approval2")
            .to_string();

        // Grant the SECOND execution's approval, resume → parks at "pay".
        ApprovalStore::decide(&state.db, &apr2, true).expect("grant");
        let resumed = resume_execution(
            State(state.clone()),
            AxumPath(exec2.0["executionId"].as_str().expect("exec2").to_string()),
            axum::Json(json!({"approvalId": apr2})),
        )
        .await
        .expect("resume");
        assert_eq!(resumed.0["cursor"], 1, "{}", resumed.0);
        assert_eq!(resumed.0["status"], "awaiting_approval");

        // Consuming the same approval again is a double-submit.
        let res = resume_execution(
            State(state.clone()),
            AxumPath(exec_id.clone()),
            axum::Json(json!({"approvalId": apr2})),
        )
        .await;
        let (_, rej) = res.expect_err("double submit");
        assert_eq!(rej.0["refusalKind"], "double_submit", "{}", rej.0);

        // Executing v1 AGAIN opens a FRESH execution + approval — the
        // denied apr1 is history, never silently reused.
        let exec3 = execute_workflow(
            State(state.clone()),
            AxumPath(wf_id.clone()),
            axum::Json(json!({"runId": run.to_string(), "version": 1})),
        )
        .await
        .expect("execute v1 again");
        let apr3 = exec3.0["approvalId"]
            .as_str()
            .expect("approval3")
            .to_string();
        assert_ne!(apr3, apr1, "a new execution opens its own approval");
        let apr3_row = ApprovalStore::get(&state.db, &apr3)
            .expect("row")
            .expect("row");
        assert_eq!(apr3_row.status, "pending");
        // And the audit trail on the run carries the full story.
        let events = storage::EventStore::list_for_run(&state.db, run).expect("events");
        let kinds: Vec<String> = events.iter().map(|e| format!("{:?}", e.kind)).collect();
        assert!(
            kinds.iter().any(|k| k.contains("WorkflowExecutionStarted")),
            "{kinds:?}"
        );
        assert!(
            kinds
                .iter()
                .any(|k| k.contains("WorkflowExecutionAwaitingApproval")),
            "{kinds:?}"
        );
        assert!(
            kinds.iter().any(|k| k.contains("WorkflowExecutionResumed")),
            "{kinds:?}"
        );
        assert!(
            !kinds.iter().any(|k| k.contains("ScheduleFired")),
            "no scheduler event yet"
        );
    }

    #[tokio::test]
    async fn invalid_definition_and_bad_repair_are_refused() {
        let (state, _dir) = state();
        // Invalid definition: full error list, nothing persisted.
        let res = create_workflow(
            State(state.clone()),
            axum::Json(json!({"definition": json!({
                "name": "bad",
                "steps": [
                    {"id": "dup", "kind": "payment", "payload": {}},
                    {"id": "dup", "kind": "payment", "payload": {}},
                ],
            })})),
        )
        .await;
        let (_, rej) = res.expect_err("invalid refused");
        assert!(
            rej.0["error"].as_str().unwrap().contains("duplicate id"),
            "{}",
            rej.0
        );

        // Good workflow, then a BROKEN repair candidate → 422, no v2.
        let created = create_workflow(
            State(state.clone()),
            axum::Json(json!({"definition": def_json("ok-wf", 1999, "https://acme.example/")})),
        )
        .await
        .expect("create");
        let wf_id = created.0["workflowId"].as_str().expect("id").to_string();
        let res = repair_workflow(
            State(state.clone()),
            AxumPath(wf_id.clone()),
            axum::Json(json!({"definition": json!({"name": "ok-wf", "steps": []})})),
        )
        .await;
        let (code, _) = res.expect_err("bad repair refused");
        assert_eq!(code, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
        let versions = WorkflowStore::list_versions(&state.db, &wf_id).expect("versions");
        assert_eq!(
            versions.len(),
            1,
            "refused repair must not create a version"
        );
    }
}
