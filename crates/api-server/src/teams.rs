//! Team endpoints (PSD §3.6 / M3-06, ADR-039): validated DAG specs,
//! wave-based execution with per-agent unique browser bindings, and
//! the artifact handoff ledger surfaced as rows + run events.
//!
//! - `POST /api/v4/teams` — create (422 with the FULL error list on
//!   cycles / duplicate names / contract violations; nothing persists).
//! - `GET /api/v4/teams/{id}` — spec + slot plan + task rows.
//! - `POST /api/v4/teams/{id}/execute {runId}` — instantiate task rows,
//!   flip wave-0 tasks ready, return the TeamSlotPlan (per-agent
//!   browser binding + (provider, model) candidates for
//!   SlotScheduler::acquire_among).
//! - `POST /api/v4/teams/{id}/tasks/{taskId}/start|complete|fail` —
//!   lifecycle; complete takes the artifacts the agent produced and
//!   advances dependents to ready; every transition appends run events.
//! - `GET /api/v4/teams/{id}/handoffs` — the artifact ledger rows
//!   (produced + handoff records with sha256 + workspace provenance).
//!
//! GPU/VRAM integration (ADR-039 §2): the slot plan IS the contract
//! with agent-runtime's SlotScheduler — the runner acquires permits
//! per wave via `acquire_among` (loaded-first, RAII). The test below
//! exercises the REAL SlotScheduler against the plan: 4 concurrent
//! agents, only 2 slots for their models → exactly the expected
//! admission order.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::{Path as AxumPath, State};
use axum::routing::{get, post};
use axum::Router;
use serde_json::{json, Value};

use storage::{facts_from_rows, TeamArtifactStore, TeamStore, TeamTaskStore};
use teams::handoff::{ArtifactLedger, ProduceInput, TaskFacts, TaskStatus};
use teams::slots::plan as slot_plan;
use teams::spec::TeamSpec;

use crate::queries::ControlPlaneState;
use crate::v4::{err, not_found, ok, parse_id, ApiResult};

fn bad_request_e(msg: &str) -> (axum::http::StatusCode, axum::response::Json<Value>) {
    (
        axum::http::StatusCode::BAD_REQUEST,
        axum::response::Json(json!({ "ok": false, "error": msg })),
    )
}

fn team_and_spec(
    state: &ControlPlaneState,
    id: &str,
) -> Result<(storage::TeamRow, TeamSpec), (axum::http::StatusCode, axum::response::Json<Value>)> {
    let row = TeamStore::get(&state.db, id)
        .map_err(err)?
        .ok_or_else(|| not_found("team"))?;
    let spec = TeamStore::spec_of(&row).map_err(err)?;
    Ok((row, spec))
}

fn facts_map_of(
    state: &ControlPlaneState,
    team_id: &str,
    spec: &TeamSpec,
) -> Result<BTreeMap<String, TaskFacts>, (axum::http::StatusCode, axum::response::Json<Value>)> {
    let rows = TeamTaskStore::list_for_team(&state.db, team_id).map_err(err)?;
    let facts = facts_from_rows(&rows, spec).map_err(err)?;
    Ok(facts.into_iter().map(|f| (f.id.clone(), f)).collect())
}

async fn create_team(
    State(state): State<Arc<ControlPlaneState>>,
    axum::Json(body): axum::Json<Value>,
) -> ApiResult {
    let spec: TeamSpec = serde_json::from_value(body["spec"].clone())
        .map_err(|e| bad_request_e(&format!("spec is not a valid TeamSpec: {e}")))?;
    // Validate HERE so the full error list comes back as 422, not the
    // store's 500 belt-and-suspenders check.
    teams::spec::validate(&spec).map_err(|errors| {
        (
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            axum::response::Json(json!({ "ok": false, "errors": errors })),
        )
    })?;
    let id = format!("team-{}", uuid::Uuid::now_v7());
    let row = TeamStore::create(&state.db, &id, &spec).map_err(err)?;
    let plan = slot_plan(&spec).map_err(|e| bad_request_e(&e.to_string()))?;
    ok(json!({
        "ok": true,
        "teamId": row.id,
        "name": row.name,
        "spec": spec,
        "slotPlan": plan,
    }))
}

async fn get_team(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult {
    let (row, spec) = team_and_spec(&state, &id)?;
    let tasks = TeamTaskStore::list_for_team(&state.db, &id).map_err(err)?;
    let plan = slot_plan(&spec).map_err(|e| bad_request_e(&e.to_string()))?;
    ok(json!({
        "ok": true,
        "team": row,
        "spec": spec,
        "slotPlan": plan,
        "tasks": tasks,
    }))
}

/// POST /api/v4/teams/{id}/execute — instantiate + flip wave 0.
async fn execute_team(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(id): AxumPath<String>,
    axum::Json(body): axum::Json<Value>,
) -> ApiResult {
    let run_raw = body["runId"].as_str().unwrap_or("").trim().to_string();
    if run_raw.is_empty() {
        return Err(bad_request_e(
            "runId is required (team executions are run-scoped audit material)",
        ));
    }
    let run_id = parse_id(&run_raw)?;
    let (_, spec) = team_and_spec(&state, &id)?;
    if !TeamTaskStore::list_for_team(&state.db, &id)
        .map_err(err)?
        .is_empty()
    {
        return Err((
            axum::http::StatusCode::CONFLICT,
            axum::response::Json(json!({
                "ok": false,
                "error": "team already has execution rows; a team runs once per run scope",
            })),
        ));
    }
    let tasks = TeamTaskStore::instantiate(&state.db, &id, &spec).map_err(err)?;
    let flipped = TeamTaskStore::advance(&state.db, &id).map_err(err)?;
    let plan = slot_plan(&spec).map_err(|e| bad_request_e(&e.to_string()))?;
    let _ = storage::EventStore::append_for_run(
        &state.db,
        run_id,
        core_domain::EventKind::TeamExecutionStarted,
        json!({
            "teamId": id,
            "tasks": tasks.len(),
            "waves": plan.waves.len(),
            "ready": flipped,
        }),
    );
    ok(json!({
        "ok": true,
        "teamId": id,
        "tasks": tasks,
        "slotPlan": plan,
        "ready": flipped,
    }))
}

async fn start_task(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath((id, task_id)): AxumPath<(String, String)>,
) -> ApiResult {
    let (_, spec) = team_and_spec(&state, &id)?;
    let _ = spec; // shape checked at create; rows are the live state
    let row = task_row(&state, &id, &task_id)?;
    if row.status != "ready" {
        return Err((
            axum::http::StatusCode::CONFLICT,
            axum::response::Json(json!({
                "ok": false,
                "error": format!("task '{task_id}' is not ready (status {})", row.status),
            })),
        ));
    }
    TeamTaskStore::start(&state.db, &row.id).map_err(err)?;
    ok(json!({ "ok": true, "taskId": task_id, "status": "running" }))
}

fn task_row(
    state: &ControlPlaneState,
    team_id: &str,
    task_id: &str,
) -> Result<storage::TeamTaskRow, (axum::http::StatusCode, axum::response::Json<Value>)> {
    TeamTaskStore::list_for_team(&state.db, team_id)
        .map_err(err)?
        .into_iter()
        .find(|r| r.task_id == task_id)
        .ok_or_else(|| not_found("team task"))
}

/// POST .../tasks/{taskId}/complete — record the produced artifacts
/// (through the pure ledger), mark the task completed, advance.
async fn complete_task(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath((id, task_id)): AxumPath<(String, String)>,
    axum::Json(body): axum::Json<Value>,
) -> ApiResult {
    let run_raw = body["runId"].as_str().unwrap_or("").trim().to_string();
    let run_id = if run_raw.is_empty() {
        None
    } else {
        Some(parse_id(&run_raw)?)
    };
    let (row, spec) = team_and_spec(&state, &id)?;
    let trow = task_row(&state, &id, &task_id)?;
    if trow.status != "running" {
        return Err((
            axum::http::StatusCode::CONFLICT,
            axum::response::Json(json!({
                "ok": false,
                "error": format!("task '{task_id}' is not running (status {})", trow.status),
            })),
        ));
    }
    let mut facts_map = facts_map_of(&state, &id, &spec)?;
    // The facts map says running; the ledger requires Running.
    let mut ledger = ArtifactLedger::default();
    let mut produced = Vec::new();
    let empty: Vec<Value> = Vec::new();
    for art in body["artifacts"].as_array().unwrap_or(&empty) {
        let input: ProduceInput = serde_json::from_value(art.clone()).map_err(|e| {
            bad_request_e(&format!(
                "artifact must have artifact+sha256 (+optional workspaceFileId): {e}"
            ))
        })?;
        let rec = ledger
            .produce(facts_map.get(&task_id).expect("facts"), input)
            .map_err(|e| {
                (
                    axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                    axum::response::Json(json!({ "ok": false, "error": e.to_string() })),
                )
            })?;
        TeamArtifactStore::record_produce(
            &state.db,
            &format!("tar-{}", uuid::Uuid::now_v7()),
            &id,
            &rec,
        )
        .map_err(err)?;
        produced.push(json!({ "artifact": rec.name, "sha256": rec.sha256 }));
    }
    TeamTaskStore::complete(&state.db, &trow.id).map_err(err)?;
    facts_map.get_mut(&task_id).expect("facts").status = TaskStatus::Completed;
    let flipped = TeamTaskStore::advance(&state.db, &id).map_err(err)?;
    if let Some(run) = run_id {
        let _ = storage::EventStore::append_for_run(
            &state.db,
            run,
            core_domain::EventKind::TeamTaskCompleted,
            json!({
                "teamId": row.id,
                "task": task_id,
                "agent": trow.agent_name,
                "produced": produced,
                "advanced": flipped,
            }),
        );
    }
    ok(json!({
        "ok": true,
        "taskId": task_id,
        "status": "completed",
        "produced": produced,
        "advanced": flipped,
    }))
}

async fn fail_task(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath((id, task_id)): AxumPath<(String, String)>,
    axum::Json(body): axum::Json<Value>,
) -> ApiResult {
    let trow = task_row(&state, &id, &task_id)?;
    let reason = body["reason"].as_str().unwrap_or("").trim().to_string();
    TeamTaskStore::fail(&state.db, &trow.id).map_err(err)?;
    if let Ok(Some(run)) = body["runId"].as_str().map(parse_id).transpose() {
        let _ = storage::EventStore::append_for_run(
            &state.db,
            run,
            core_domain::EventKind::TeamTaskFailed,
            json!({
                "teamId": id,
                "task": task_id,
                "agent": trow.agent_name,
                "reason": reason,
            }),
        );
    }
    ok(json!({ "ok": true, "taskId": task_id, "status": "failed" }))
}

async fn handoffs(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult {
    let rows = TeamArtifactStore::list_for_team(&state.db, &id).map_err(err)?;
    ok(json!({ "ok": true, "handoffs": rows }))
}

pub fn router() -> Router<Arc<ControlPlaneState>> {
    Router::new()
        .route("/api/v4/teams", post(create_team))
        .route("/api/v4/teams/{id}", get(get_team))
        .route("/api/v4/teams/{id}/execute", post(execute_team))
        .route("/api/v4/teams/{id}/tasks/{task_id}/start", post(start_task))
        .route(
            "/api/v4/teams/{id}/tasks/{task_id}/complete",
            post(complete_task),
        )
        .route("/api/v4/teams/{id}/tasks/{task_id}/fail", post(fail_task))
        .route("/api/v4/teams/{id}/handoffs", get(handoffs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Arc as StdArc;

    use crate::queries::{ControlPlaneConfig, ControlPlaneState};
    use crate::v4b::BrowserRuntimeState;

    fn state() -> (StdArc<ControlPlaneState>, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tmpdir");
        let db = storage::Db::open(&dir.path().join("teams-test.db")).expect("db");
        let config = ControlPlaneConfig {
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

    fn scout_spec() -> Value {
        json!({
            "name": "acme-scout",
            "agents": [
                {"name": "scout", "role": "research", "provider": "lm_studio", "model": "qwen3-8b"},
                {"name": "writer", "role": "author", "provider": "lm_studio", "model": "qwen3-32b"}
            ],
            "tasks": [
                {"id": "scrape", "agent": "scout", "produces": ["raw-leads"]},
                {"id": "draft", "agent": "writer", "depends_on": ["scrape"], "consumes": ["raw-leads"]}
            ],
        })
    }

    #[tokio::test]
    async fn create_execute_complete_consumes_the_dag_and_ledger() {
        let (state, _dir) = state();
        let run = core_domain::LbapId::generate();

        let created = create_team(
            State(state.clone()),
            axum::Json(json!({ "spec": scout_spec() })),
        )
        .await
        .expect("create");
        let team_id = created.0["teamId"].as_str().expect("id").to_string();
        // Slot plan came back with unique browser bindings.
        let bindings = created.0["slotPlan"]["bindings"]
            .as_array()
            .expect("bindings");
        let idx: Vec<i64> = bindings
            .iter()
            .map(|b| b["browser_index"].as_i64().expect("idx"))
            .collect();
        let mut sorted_idx = idx.clone();
        sorted_idx.sort_unstable();
        assert_eq!(sorted_idx, vec![0, 1], "unique browser slots");

        let exec = execute_team(
            State(state.clone()),
            AxumPath(team_id.clone()),
            axum::Json(json!({ "runId": run.to_string() })),
        )
        .await
        .expect("execute");
        assert_eq!(exec.0["ready"], json!(["scrape"]), "{}", exec.0);

        // start → complete with artifact → draft flips ready.
        let started = start_task(
            State(state.clone()),
            AxumPath((team_id.clone(), "scrape".to_string())),
        )
        .await
        .expect("start");
        assert_eq!(started.0["status"], "running");
        let done = complete_task(
            State(state.clone()),
            AxumPath((team_id.clone(), "scrape".to_string())),
            axum::Json(json!({
                "runId": run.to_string(),
                "artifacts": [{"artifact": "raw-leads", "sha256": "c0ffee", "workspace_file_id": "wsf-1"}],
            })),
        )
        .await
        .expect("complete");
        assert_eq!(done.0["advanced"], json!(["draft"]), "{}", done.0);

        // Handoffs show produced + (after consume) handoff rows; here
        // at least the produced row exists with provenance.
        let rows = handoffs(State(state.clone()), AxumPath(team_id.clone()))
            .await
            .expect("handoffs");
        let arr = rows.0["handoffs"].as_array().expect("rows");
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["kind"], "produced");
        assert_eq!(arr[0]["producer_agent"], "scout");
        assert_eq!(arr[0]["workspace_file_id"], "wsf-1");

        // Audit trail: TeamExecutionStarted + TeamTaskCompleted.
        let events = storage::EventStore::list_for_run(&state.db, run).expect("events");
        let kinds: Vec<String> = events.iter().map(|e| format!("{:?}", e.kind)).collect();
        assert!(
            kinds.iter().any(|k| k.contains("TeamExecutionStarted")),
            "{kinds:?}"
        );
        assert!(
            kinds.iter().any(|k| k.contains("TeamTaskCompleted")),
            "{kinds:?}"
        );

        // Re-execute is refused (one run scope per team).
        let res = execute_team(
            State(state.clone()),
            AxumPath(team_id),
            axum::Json(json!({ "runId": run.to_string() })),
        )
        .await;
        let (code, _) = res.expect_err("double execute");
        assert_eq!(code, axum::http::StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn invalid_specs_get_the_full_error_list_and_nothing_persists() {
        let (state, _dir) = state();
        let res = create_team(
            State(state.clone()),
            axum::Json(json!({ "spec": json!({
                "name": "loop",
                "agents": [
                    {"name": "dup", "provider": "p", "model": "m"},
                    {"name": "dup", "provider": "p", "model": "m"}
                ],
                "tasks": [
                    {"id": "x", "agent": "a", "depends_on": ["y"]},
                    {"id": "y", "agent": "a", "depends_on": ["x"]}
                ],
            })})),
        )
        .await;
        let (code, rej) = res.expect_err("invalid refused");
        assert_eq!(
            code,
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            rej.0
        );
        let errors: Vec<String> = rej.0["errors"]
            .as_array()
            .expect("error list")
            .iter()
            .map(|e| e.as_str().expect("str").to_string())
            .collect();
        assert!(
            errors.iter().any(|e| e.contains("duplicate agent name")),
            "{errors:?}"
        );
        assert!(
            errors.iter().any(|e| e.contains("unknown agent")),
            "{errors:?}"
        );
        assert!(
            errors.iter().any(|e| e.contains("cycle detected")),
            "{errors:?}"
        );
    }

    /// THE M3-06 SLOT SCHEDULER INTEGRATION: the real SlotScheduler
    /// (M1-07) admits the wave plan's agents. The 4-agent wave-0 team
    /// (the M3-08 concurrent shape) maps to per-(provider, model)
    /// candidates; with one turn per slot, a SECOND agent on the same
    /// model BLOCKS until the first permit drops (RAII) — the plan
    /// tells the runner to queue, never to over-admit VRAM.
    #[tokio::test]
    async fn slot_scheduler_admits_wave_agents_per_model_slots() {
        use agent_runtime::slot_scheduler::{ModelCandidate, SlotScheduler, SlotSchedulerConfig};
        use std::time::Duration;

        let team: TeamSpec = serde_json::from_value(json!({
            "name": "quad",
            "agents": [
                {"name": "a1", "provider": "lm_studio", "model": "qwen3-8b"},
                {"name": "a2", "provider": "lm_studio", "model": "qwen3-8b"},
                {"name": "a3", "provider": "ollama", "model": "llama3.1-8b"},
                {"name": "a4", "provider": "ollama", "model": "llama3.1-8b"}
            ],
            "tasks": [
                {"id": "t1", "agent": "a1"},
                {"id": "t2", "agent": "a2"},
                {"id": "t3", "agent": "a3"},
                {"id": "t4", "agent": "a4"}
            ],
        }))
        .expect("team");
        let plan = slot_plan(&team).expect("plan");
        assert_eq!(plan.waves.len(), 1, "all four run in wave 0");

        let scheduler = std::sync::Arc::new(
            SlotScheduler::new(SlotSchedulerConfig {
                max_concurrent_turns: 1,
            })
            .expect("scheduler"),
        );

        let cand = |b: &teams::slots::AgentBinding| ModelCandidate {
            provider: b.provider.clone(),
            model_id: b.model.clone(),
        };
        let lm: Vec<ModelCandidate> = plan.waves[0]
            .agents
            .iter()
            .filter(|a| a.provider == "lm_studio")
            .map(cand)
            .collect();
        let ol: Vec<ModelCandidate> = plan.waves[0]
            .agents
            .iter()
            .filter(|a| a.provider == "ollama")
            .map(cand)
            .collect();
        assert_eq!(lm.len(), 2);
        assert_eq!(ol.len(), 2);

        let empty_loaded = std::collections::HashSet::new();
        // a1 (lm_studio) and a3 (ollama) admit immediately — distinct slots.
        let p1 = scheduler.acquire_among(&lm, &empty_loaded).await;
        let p3 = scheduler.acquire_among(&ol, &empty_loaded).await;
        assert_eq!(p1.slot(), ("lm_studio", "qwen3-8b"));
        assert_eq!(p3.slot(), ("ollama", "llama3.1-8b"));

        // a2 wants the SAME lm_studio slot — it must BLOCK while a1
        // holds the only permit (no VRAM over-admission).
        let waiter = tokio::spawn({
            let scheduler = std::sync::Arc::clone(&scheduler);
            let lm = lm.clone();
            let loaded = std::collections::HashSet::new();
            async move { scheduler.acquire_among(&lm, &loaded).await }
        });
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(
            !waiter.is_finished(),
            "second agent on a saturated slot must block, not over-admit"
        );

        // a1 finishes — RAII release — a2 gets in.
        drop(p1);
        let p2 = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("join within timeout")
            .expect("task ok");
        assert_eq!(p2.slot(), ("lm_studio", "qwen3-8b"));
        drop(p2);
        drop(p3);
    }
}
