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
use workflow_engine::engine::{ExecutionState, ExecutionStatus, WorkflowDef, WorkflowError};
use workflow_engine::repair::repair_gate;
use workflow_engine::{StepRunner, WorkflowExecutor};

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

/// M9-05: the collection list the UI page renders — one row per workflow
/// (its LATEST version), creation order. Version history stays on
/// GET /{id} (list_versions); definitions are never bulk-shipped.
async fn list_workflows(State(state): State<Arc<ControlPlaneState>>) -> ApiResult {
    let rows = WorkflowStore::list(&state.db).map_err(err)?;
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "id": r.id,
                "name": r.name,
                "version": r.version,
                "sourceRunId": r.source_run_id,
                "createdAt": r.created_at,
            })
        })
        .collect();
    let total = items.len();
    ok(json!({ "items": items, "totalItems": total }))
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

    // M3-07 (ADR-040): `executeSteps: true` RUNS the auto-decided
    // steps through the configured runner with real on_failure
    // semantics; the default stays the M3-05 decision-only walk.
    let execute_steps = body["executeSteps"].as_bool().unwrap_or(false);

    let exec_id = format!("wex-{}", uuid::Uuid::now_v7());
    let mut exec = WorkflowExecutionStore::create(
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

    if execute_steps {
        let runner: Arc<dyn StepRunner + Send + Sync> =
            state.step_runner.clone().ok_or_else(|| {
                bad_request_e("executeSteps=true requires a configured step runner; none is set")
            })?;
        let executor = WorkflowExecutor::new(def.clone(), policy.clone());
        let done = executor.execute(&*runner);
        if let ExecutionStatus::Failed { errors } = &done.status {
            let _ = storage::EventStore::append_for_run(
                &state.db,
                run_id,
                core_domain::EventKind::WorkflowExecutionFailed,
                json!({
                    "executionId": exec.id,
                    "errors": errors,
                }),
            );
        }
        exec = WorkflowExecutionStore::save_state(&state.db, &exec.id, &done).map_err(err)?;
    }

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
    // M3-07 (ADR-040): `executeSteps: true` runs the APPROVED step
    // itself through the runner, then the rest of the walk; the
    // digest check and error mapping are identical (grant binds the
    // digest, not success).
    let execute_steps = body["executeSteps"].as_bool().unwrap_or(false);
    let exec = if execute_steps {
        let runner: Arc<dyn StepRunner + Send + Sync> =
            state.step_runner.clone().ok_or_else(|| {
                bad_request_e("executeSteps=true requires a configured step runner; none is set")
            })?;
        let row = WorkflowExecutionStore::get(&state.db, &id)
            .map_err(err)?
            .ok_or_else(|| not_found("execution"))?;
        let parked: ExecutionState = serde_json::from_str(&row.state_json)
            .map_err(|e| bad_request_e(&format!("execution state unreadable: {e}")))?;
        let wf_row = WorkflowStore::get_version(&state.db, &row.workflow_id, row.version)
            .map_err(err)?
            .ok_or_else(|| not_found("workflow version"))?;
        let def: WorkflowDef = serde_json::from_str(&wf_row.definition_json)
            .map_err(|e| bad_request_e(&format!("stored definition unreadable: {e}")))?;
        let executor = WorkflowExecutor::new(def, policy.clone());
        let done = executor
            .resume_executed(&parked, &approval.action_digest, &*runner)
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
        if let ExecutionStatus::Failed { errors } = &done.status {
            let run_id = parse_id(&row.run_id)?;
            let _ = storage::EventStore::append_for_run(
                &state.db,
                run_id,
                core_domain::EventKind::WorkflowExecutionFailed,
                json!({ "executionId": id, "errors": errors }),
            );
        }
        WorkflowExecutionStore::save_state(&state.db, &id, &done).map_err(err)?
    } else {
        WorkflowExecutionStore::resume(&state.db, &id, &approval.action_digest, &policy).map_err(
            |e| match e {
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
            },
        )?
    };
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
    // Gate wiring for the NEXT gate (M3-07 fix): a resumed walk that
    // parks at a new step auto-opens its pending approval row — the
    // human grants via the SAME M3-04 endpoints, digest included.
    let mut next_approval_id: Option<String> = None;
    if exec.status == "awaiting_approval" {
        let state_json: ExecutionState = serde_json::from_str(&exec.state_json)
            .map_err(|e| bad_request_e(&format!("execution state unreadable: {e}")))?;
        if let ExecutionStatus::AwaitingApproval {
            step,
            digest,
            reasons,
        } = &state_json.status
        {
            let apr_id = format!("apr-{}", uuid::Uuid::now_v7());
            ApprovalStore::create(
                &state.db,
                storage::approvals::NewApproval {
                    id: &apr_id,
                    run_id: &exec.run_id,
                    session_id: None,
                    action_kind: "workflow_step",
                    action_digest: digest,
                    payload_json: &serde_json::to_string(&json!({
                        "executionId": exec.id,
                        "step": step,
                    }))
                    .map_err(|e| bad_request_e(&format!("payload serialization: {e}")))?,
                    reasons_json: &serde_json::to_string(reasons)
                        .map_err(|e| bad_request_e(&format!("reasons serialization: {e}")))?,
                    status: "pending",
                },
            )
            .map_err(err)?;
            next_approval_id = Some(apr_id);
        }
    }
    ok(json!({
        "ok": true,
        "executionId": exec.id,
        "status": exec.status,
        "cursor": exec.cursor,
        "approvalId": next_approval_id,
    }))
}

pub fn router() -> Router<Arc<ControlPlaneState>> {
    Router::new()
        .route(
            "/api/v4/workflows",
            post(create_workflow).get(list_workflows),
        )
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
    // `?workflowId=` keeps the SDK contract (per-workflow list); without
    // it the Studio tab gets the global recent list — the old hard 400
    // fired on every tab render (v2.0.3 fix).
    let rows = match params.get("workflowId").map(String::as_str) {
        Some(wf) if !wf.is_empty() => {
            WorkflowExecutionStore::list_for_workflow(&state.db, wf).map_err(err)?
        }
        _ => WorkflowExecutionStore::list_recent(&state.db, 50).map_err(err)?,
    };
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

    fn def_json(name: &str, amount: i64, url: &str) -> Value {
        json!({
            "name": name,
            "steps": [
                {"id": "open", "kind": "navigate", "payload": {"url": url}},
                {"id": "pay", "kind": "payment", "payload": {"amount_cents": amount, "merchant": "ACME"}},
            ],
        })
    }

    /// Deterministic fake step runner for the executed-walk tests.
    struct ScriptedStepRunner {
        ok: Vec<&'static str>,
        error: String,
    }

    impl workflow_engine::StepRunner for ScriptedStepRunner {
        fn run(&self, step: &workflow_engine::StepDef) -> Result<serde_json::Value, String> {
            if self.ok.contains(&step.id.as_str()) {
                Ok(json!({ "step": step.id, "done": true }))
            } else {
                Err(self.error.clone())
            }
        }
    }

    fn state_with_runner(
        ok: Vec<&'static str>,
        error: &str,
    ) -> (StdArc<ControlPlaneState>, tempfile::TempDir) {
        let (state, dir) = state();
        let mut inner: ControlPlaneState =
            Arc::try_unwrap(state).map_err(|_| ()).expect("exclusive");
        inner.step_runner = Some(StdArc::new(ScriptedStepRunner {
            ok,
            error: error.to_string(),
        }));
        (StdArc::new(inner), dir)
    }

    #[tokio::test]
    async fn execute_steps_runs_auto_steps_and_stops_on_failure_with_verbatim_error() {
        let (state, _dir) =
            state_with_runner(vec!["open"], "host worker unavailable: socket missing");
        let run = core_domain::LbapId::generate();
        // Two navigate steps on allowed-ish hosts: under the strict
        // default policy every navigation requires approval, so the
        // execution parks at step 1 — then the executed resume runs
        // the approved step (failing) per on_failure.
        let created = create_workflow(
            State(state.clone()),
            axum::Json(json!({
                "definition": {
                    "name": "acme-exec",
                    "steps": [
                        {"id": "open", "kind": "navigate", "payload": {"url": "https://a.example"}},
                        {"id": "pay", "kind": "payment", "payload": {"amount_cents": 100}}
                    ]
                },
                "sourceRunId": run.to_string()
            })),
        )
        .await
        .expect("create");
        let wf_id = created.0["workflowId"].as_str().expect("id").to_string();
        // Strict policy: the FIRST gate is the navigation step.
        let parked = execute_workflow(
            State(state.clone()),
            AxumPath(wf_id.clone()),
            axum::Json(json!({"runId": run.to_string()})),
        )
        .await
        .expect("execute");
        let exec_id = parked.0["executionId"].as_str().expect("exec").to_string();
        let apr1 = parked.0["approvalId"].as_str().expect("apr").to_string();
        ApprovalStore::decide(&state.db, &apr1, true).expect("grant");
        // Executed resume 1: 'open' RUNS (approved-executed), then the
        // walk parks at the payment gate.
        let r1 = resume_execution(
            State(state.clone()),
            AxumPath(exec_id.clone()),
            axum::Json(json!({
                "approvalId": apr1,
                "executeSteps": true,
                "runId": run.to_string()
            })),
        )
        .await
        .expect("resume 1");
        assert_eq!(r1.0["status"], "awaiting_approval", "{}", r1.0);
        let apr2 = r1.0["approvalId"].as_str().expect("apr2").to_string();
        ApprovalStore::decide(&state.db, &apr2, true).expect("grant");
        // Executed resume 2: the approved step FAILS via the runner
        // (runner is scripted to fail everything) — on_failure stop.
        let r2 = resume_execution(
            State(state.clone()),
            AxumPath(exec_id.clone()),
            axum::Json(json!({
                "approvalId": apr2,
                "executeSteps": true,
                "runId": run.to_string()
            })),
        )
        .await
        .expect("resume 2");
        assert_eq!(r2.0["status"], "failed", "{}", r2.0);
        // Persisted state carries the verbatim error.
        let row = WorkflowExecutionStore::get(&state.db, &exec_id)
            .expect("get")
            .expect("row");
        assert!(
            row.state_json
                .contains("host worker unavailable: socket missing"),
            "{}",
            row.state_json
        );
        let events = storage::EventStore::list_for_run(&state.db, run).expect("events");
        let kinds: Vec<String> = events.iter().map(|e| format!("{:?}", e.kind)).collect();
        assert!(
            kinds.iter().any(|k| k.contains("WorkflowExecutionFailed")),
            "{kinds:?}"
        );
    }

    #[tokio::test]
    async fn execute_steps_success_completes_and_approved_step_runs_once() {
        let (state, _dir) = state_with_runner(vec!["open", "pay"], "unused");
        let run = core_domain::LbapId::generate();
        let created = create_workflow(
            State(state.clone()),
            axum::Json(json!({
                "definition": {
                    "name": "acme-exec-2",
                    "steps": [
                        {"id": "open", "kind": "navigate", "payload": {"url": "https://a.example"}},
                        {"id": "pay", "kind": "payment", "payload": {"amount_cents": 100}}
                    ]
                },
                "sourceRunId": run.to_string()
            })),
        )
        .await
        .expect("create");
        let wf_id = created.0["workflowId"].as_str().expect("id").to_string();
        let parked = execute_workflow(
            State(state.clone()),
            AxumPath(wf_id),
            axum::Json(json!({"runId": run.to_string()})),
        )
        .await
        .expect("execute");
        let exec_id = parked.0["executionId"].as_str().expect("exec").to_string();
        let apr1 = parked.0["approvalId"].as_str().expect("apr").to_string();
        ApprovalStore::decide(&state.db, &apr1, true).expect("grant");
        let r1 = resume_execution(
            State(state.clone()),
            AxumPath(exec_id.clone()),
            axum::Json(json!({
                "approvalId": apr1,
                "executeSteps": true,
                "runId": run.to_string()
            })),
        )
        .await
        .expect("resume 1");
        assert_eq!(r1.0["status"], "awaiting_approval", "{}", r1.0);
        let apr2 = r1.0["approvalId"].as_str().expect("apr2").to_string();
        ApprovalStore::decide(&state.db, &apr2, true).expect("grant");
        let r2 = resume_execution(
            State(state.clone()),
            AxumPath(exec_id.clone()),
            axum::Json(json!({
                "approvalId": apr2,
                "executeSteps": true,
                "runId": run.to_string()
            })),
        )
        .await
        .expect("resume 2");
        assert_eq!(r2.0["status"], "completed", "{}", r2.0);
        let row = WorkflowExecutionStore::get(&state.db, &exec_id)
            .expect("get")
            .expect("row");
        let state_json: ExecutionState = serde_json::from_str(&row.state_json).expect("parse");
        let pay = state_json
            .outcomes
            .iter()
            .find(|o| o.step == "pay")
            .expect("pay");
        assert_eq!(pay.via, "approved-executed", "{}", pay.via);
        let open = state_json
            .outcomes
            .iter()
            .find(|o| o.step == "open")
            .expect("open");
        assert_eq!(open.via, "approved-executed");
        // Double-submit after completion is still refused.
        let res = resume_execution(
            State(state.clone()),
            AxumPath(exec_id),
            axum::Json(json!({"approvalId": apr2})),
        )
        .await;
        let (_, rej) = res.expect_err("consumed grant refused");
        // The grant was spent at resume 2 — the consume gate is the
        // refusal that fires (digest-bound, single-use).
        assert_eq!(rej.0["refusalKind"], "double_submit", "{}", rej.0);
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
