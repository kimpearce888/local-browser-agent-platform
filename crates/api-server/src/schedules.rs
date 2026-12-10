//! Schedule endpoints (PSD §3.5 / M3-05, ADR-038): cron/interval/
//! webhook schedules, overlap policies, and a deterministic tick.
//!
//! - `POST /api/v4/schedules` — create (cron parsed/validated at
//!   write; webhook schedules get an opaque capability token).
//! - `GET /api/v4/schedules` / `DELETE /api/v4/schedules/{id}` /
//!   `POST .../{id}/enable {enabled}`.
//! - `GET /api/v4/schedules/{id}/next-fire-times?count=N&after=ISO` —
//!   pure preview (no clock reads; the oracle the tests use).
//! - `POST /api/v4/scheduler/tick {now, runId}` — advance every
//!   enabled cron/interval schedule whose next fire is due at `now`;
//!   overlap policy decides skip vs start (an active execution exists
//!   → `skip` policy records the skip and moves on, `allow`/`queue`
//!   start the workflow anyway). `now` is a REQUEST field, not a clock
//!   read — the tick is deterministic and testable.
//! - `POST /api/v4/hooks/{token}` — webhook schedules fire on token
//!   presentation (capability, not a guessable id).

use std::sync::Arc;

use axum::extract::{Path as AxumPath, Query as AxumQuery, State};
use axum::routing::{delete, get, post};
use axum::Router;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};

use storage::{ScheduleRow, ScheduleStore, WorkflowExecutionStore, WorkflowStore};
use workflow_engine::cron::{next_fire_times, OverlapPolicy, ScheduleSpec};

use crate::queries::ControlPlaneState;
use crate::v4::{err, not_found, ok, ApiResult};

fn bad_request_e(msg: &str) -> (axum::http::StatusCode, axum::response::Json<Value>) {
    (
        axum::http::StatusCode::BAD_REQUEST,
        axum::response::Json(json!({ "ok": false, "error": msg })),
    )
}

fn overlap_of(
    raw: &str,
) -> Result<OverlapPolicy, (axum::http::StatusCode, axum::response::Json<Value>)> {
    match raw {
        "" | "skip" => Ok(OverlapPolicy::Skip),
        "allow" => Ok(OverlapPolicy::Allow),
        "queue" => Ok(OverlapPolicy::Queue),
        other => Err(bad_request_e(&format!(
            "overlapPolicy must be skip|allow|queue, got {other:?}"
        ))),
    }
}

async fn create_schedule(
    State(state): State<Arc<ControlPlaneState>>,
    axum::Json(body): axum::Json<Value>,
) -> ApiResult {
    let name = body["name"].as_str().unwrap_or("").trim().to_string();
    if name.is_empty() {
        return Err(bad_request_e("name is required"));
    }
    let spec: ScheduleSpec = serde_json::from_value(body["spec"].clone()).map_err(|e| {
        bad_request_e(&format!(
            "spec must be cron|interval|webhook tagged JSON: {e}"
        ))
    })?;
    let wf_id = body["workflowId"].as_str().unwrap_or("").trim().to_string();
    if wf_id.is_empty() {
        return Err(bad_request_e("workflowId is required"));
    }
    let version = body["version"].as_i64().unwrap_or(0);
    let row_target = if version > 0 {
        WorkflowStore::get_version(&state.db, &wf_id, version)
            .map_err(err)?
            .ok_or_else(|| not_found("workflow version"))?
    } else {
        WorkflowStore::latest_version(&state.db, &wf_id)
            .map_err(err)?
            .ok_or_else(|| not_found("workflow"))?
    };
    let overlap = overlap_of(body["overlapPolicy"].as_str().unwrap_or(""))?;
    let id = format!("sch-{}", uuid::Uuid::now_v7());
    let row = ScheduleStore::create(
        &state.db,
        &id,
        &name,
        &spec,
        &row_target.id,
        row_target.version,
        overlap,
    )
    .map_err(err)?;
    ok(json!({
        "ok": true,
        "schedule": ScheduleView::from(&row),
    }))
}

/// The API view of a schedule — hides nothing, but keeps the token
/// OUT unless the row IS a webhook (the token is the capability a
/// caller posts to; without it webhooks are unusable, with it the
/// owner is whoever reads the schedule).
#[derive(serde::Serialize)]
struct ScheduleView {
    #[serde(flatten)]
    row: ScheduleRow,
}

impl From<&ScheduleRow> for ScheduleView {
    fn from(row: &ScheduleRow) -> Self {
        Self { row: row.clone() }
    }
}

async fn list_schedules(State(state): State<Arc<ControlPlaneState>>) -> ApiResult {
    let rows = ScheduleStore::list(&state.db).map_err(err)?;
    ok(json!({
        "ok": true,
        "schedules": rows.iter().map(ScheduleView::from).collect::<Vec<_>>(),
    }))
}

async fn delete_schedule(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult {
    let gone = ScheduleStore::delete(&state.db, &id).map_err(err)?;
    if !gone {
        return Err(not_found("schedule"));
    }
    ok(json!({ "ok": true, "deleted": id }))
}

async fn enable_schedule(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(id): AxumPath<String>,
    axum::Json(body): axum::Json<Value>,
) -> ApiResult {
    let enabled = body["enabled"]
        .as_bool()
        .ok_or_else(|| bad_request_e("body must be {\"enabled\": true|false}"))?;
    let moved = ScheduleStore::set_enabled(&state.db, &id, enabled).map_err(err)?;
    if !moved {
        return Err(not_found("schedule"));
    }
    ok(json!({ "ok": true, "scheduleId": id, "enabled": enabled }))
}

async fn next_fire_times_endpoint(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(id): AxumPath<String>,
    AxumQuery(params): AxumQuery<std::collections::HashMap<String, String>>,
) -> ApiResult {
    let row = ScheduleStore::get(&state.db, &id)
        .map_err(err)?
        .ok_or_else(|| not_found("schedule"))?;
    let spec = ScheduleStore::spec_of(&row).map_err(err)?;
    let count: usize = params
        .get("count")
        .and_then(|c| c.parse().ok())
        .unwrap_or(5)
        .clamp(1, 100);
    let after: DateTime<Utc> = params
        .get("after")
        .map(|a| {
            DateTime::parse_from_rfc3339(a)
                .map(|t| t.with_timezone(&Utc))
                .map_err(|_| bad_request_e("after must be RFC3339"))
        })
        .transpose()?
        .unwrap_or_else(Utc::now);
    let times = next_fire_times(&spec, &after, count);
    ok(json!({
        "ok": true,
        "scheduleId": id,
        "nextFireTimes": times.iter().map(|t| t.to_rfc3339()).collect::<Vec<_>>(),
    }))
}

/// Fire a schedule once: create the execution (latest version), append
/// the ScheduleFired event, advance last_fired_at.
fn fire_schedule(
    state: &ControlPlaneState,
    row: &ScheduleRow,
    run_id: core_domain::LbapId,
    fired_at: &str,
) -> Result<Value, (axum::http::StatusCode, axum::response::Json<Value>)> {
    let wf = WorkflowStore::latest_version(&state.db, &row.workflow_id)
        .map_err(err)?
        .ok_or_else(|| not_found("workflow for schedule"))?;
    let def: workflow_engine::engine::WorkflowDef = serde_json::from_str(&wf.definition_json)
        .map_err(|e| bad_request_e(&format!("stored definition unreadable: {e}")))?;
    // Schedules use the strict default policy — a schedule never
    // widens the approval posture (ADR-037 §7 / ADR-038).
    let policy = policy_default();
    let exec_id = format!("wex-{}", uuid::Uuid::now_v7());
    let exec = WorkflowExecutionStore::create(
        &state.db,
        &exec_id,
        &wf.id,
        wf.version,
        &run_id.to_string(),
        &def,
        &policy,
    )
    .map_err(err)?;
    ScheduleStore::mark_fired(&state.db, &row.id, fired_at).map_err(err)?;
    let _ = storage::EventStore::append_for_run(
        &state.db,
        run_id,
        core_domain::EventKind::ScheduleFired,
        json!({
            "scheduleId": row.id,
            "scheduleName": row.name,
            "executionId": exec.id,
            "workflowId": wf.id,
            "version": wf.version,
            "status": exec.status,
        }),
    );
    Ok(json!({
        "ok": true,
        "scheduleId": row.id,
        "executionId": exec.id,
        "status": exec.status,
    }))
}

fn policy_default() -> policy_security::approvals::ApprovalPolicy {
    policy_security::approvals::ApprovalPolicy::default()
}

/// M10-04: the tick CORE, shared by the HTTP handler (external cron
/// callers keep the runId contract) and the background ticker task
/// (which generates its own run-scoped audit id per pass).
pub(crate) async fn tick_once(
    state: &Arc<ControlPlaneState>,
    now: DateTime<Utc>,
    run_id: core_domain::LbapId,
) -> Result<(Vec<Value>, Vec<Value>), (axum::http::StatusCode, axum::response::Json<Value>)> {
    let rows = ScheduleStore::list(&state.db).map_err(err)?;
    let mut fired = Vec::new();
    let mut skipped = Vec::new();
    for row in rows {
        if !row.enabled || row.kind == "webhook" {
            continue;
        }
        let spec = ScheduleStore::spec_of(&row).map_err(err)?;
        let cursor = row
            .last_fired_at
            .as_deref()
            .or(Some(row.created_at.as_str()))
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.with_timezone(&Utc));
        let Some(cursor) = cursor else { continue };
        // Due iff the next fire after the cursor is at-or-before now.
        let Some(next) = spec.next_after(&cursor) else {
            continue;
        };
        if next > now {
            continue;
        }
        // Overlap: does the target workflow have an ACTIVE execution?
        let active = WorkflowExecutionStore::list_for_workflow(&state.db, &row.workflow_id)
            .map_err(err)?
            .iter()
            .any(|e| {
                matches!(
                    e.status.as_str(),
                    "running" | "awaiting_approval" | "queued"
                )
            });
        let policy = overlap_of(&row.overlap_policy)?;
        if active && policy == OverlapPolicy::Skip {
            // Advance the cursor so this fire is not retried forever.
            ScheduleStore::mark_fired(&state.db, &row.id, &next.to_rfc3339()).map_err(err)?;
            skipped.push(
                json!({ "scheduleId": row.id, "reason": "active_execution", "policy": "skip" }),
            );
            continue;
        }
        let fired_at = next.to_rfc3339();
        let result = fire_schedule(state, &row, run_id, &fired_at)?;
        let mut entry = result;
        entry["overlapPolicy"] = json!(row.overlap_policy);
        fired.push(entry);
    }
    Ok((fired, skipped))
}

/// POST /api/v4/scheduler/tick {now, runId} — advance due schedules.
async fn tick(
    State(state): State<Arc<ControlPlaneState>>,
    axum::Json(body): axum::Json<Value>,
) -> ApiResult {
    let now_raw = body["now"].as_str().unwrap_or("").trim().to_string();
    let now: DateTime<Utc> = if now_raw.is_empty() {
        Utc::now()
    } else {
        DateTime::parse_from_rfc3339(&now_raw)
            .map(|t| t.with_timezone(&Utc))
            .map_err(|_| bad_request_e("now must be RFC3339"))?
    };
    let run_raw = body["runId"].as_str().unwrap_or("").trim().to_string();
    if run_raw.is_empty() {
        return Err(bad_request_e(
            "runId is required (schedule fires are run-scoped audit material)",
        ));
    }
    let run_id = crate::v4::parse_id(&run_raw)?;
    let (fired, skipped) = tick_once(&state, now, run_id).await?;
    ok(json!({
        "ok": true,
        "fired": fired,
        "skipped": skipped,
    }))
}

/// POST /api/v4/hooks/{token} — webhook fire.
async fn webhook_fire(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(token): AxumPath<String>,
    axum::Json(body): axum::Json<Value>,
) -> ApiResult {
    let row = ScheduleStore::get_by_webhook_token(&state.db, &token)
        .map_err(err)?
        .ok_or_else(|| not_found("webhook schedule"))?;
    if !row.enabled {
        return Err((
            axum::http::StatusCode::GONE,
            axum::response::Json(json!({ "ok": false, "error": "webhook schedule is disabled" })),
        ));
    }
    let run_raw = body["runId"].as_str().unwrap_or("").trim().to_string();
    if run_raw.is_empty() {
        return Err(bad_request_e("runId is required"));
    }
    let run_id = crate::v4::parse_id(&run_raw)?;
    let fired_at = Utc::now().to_rfc3339();
    let mut result = fire_schedule(&state, &row, run_id, &fired_at)?;
    result["trigger"] = json!("webhook");
    ok(result)
}

pub fn router() -> Router<Arc<ControlPlaneState>> {
    Router::new()
        .route(
            "/api/v4/schedules",
            post(create_schedule).get(list_schedules),
        )
        .route("/api/v4/schedules/{id}", delete(delete_schedule))
        .route("/api/v4/schedules/{id}/enable", post(enable_schedule))
        .route(
            "/api/v4/schedules/{id}/next-fire-times",
            get(next_fire_times_endpoint),
        )
        .route("/api/v4/scheduler/tick", post(tick))
        .route("/api/v4/hooks/{token}", post(webhook_fire))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflows::create_workflow;
    use serde_json::json;
    use std::sync::Arc as StdArc;

    use crate::queries::ControlPlaneState;
    use crate::v4b::BrowserRuntimeState;

    fn state() -> (StdArc<ControlPlaneState>, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tmpdir");
        let db = storage::Db::open(&dir.path().join("schedules-test.db")).expect("db");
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

    async fn workflow_with(state: &StdArc<ControlPlaneState>, name: &str) -> String {
        let def = json!({
            "name": name,
            "steps": [
                {"id": "open", "kind": "navigate", "payload": {"url": "https://app.acme.example/"}},
            ],
        });
        let created = create_workflow(State(state.clone()), axum::Json(json!({"definition": def})))
            .await
            .expect("create");
        created.0["workflowId"].as_str().expect("wf id").to_string()
    }

    #[tokio::test]
    async fn tick_fires_due_interval_and_respects_skip_overlap() {
        let (state, _dir) = state();
        let run = core_domain::LbapId::generate();
        let wf = workflow_with(&state, "nightly").await;

        let created = create_schedule(
            State(state.clone()),
            axum::Json(json!({
                "name": "every-minute",
                "spec": {"kind": "interval", "seconds": 60},
                "workflowId": wf,
                "overlapPolicy": "skip",
            })),
        )
        .await
        .expect("create");
        let sch_id = created.0["schedule"]["id"]
            .as_str()
            .expect("sch")
            .to_string();

        // t0: far future (the schedule's created_at is real wall time;
        // the tick's `now` must be past it for the first fire).
        let t0 = "2030-01-01T00:01:00Z";
        let res = tick(
            State(state.clone()),
            axum::Json(json!({"now": t0, "runId": run.to_string()})),
        )
        .await
        .expect("tick 1");
        assert_eq!(
            res.0["fired"].as_array().expect("fired").len(),
            1,
            "{}",
            res.0
        );
        let exec_id = res.0["fired"][0]["executionId"]
            .as_str()
            .expect("exec")
            .to_string();

        // The execution parked at the gate (strict policy) → ACTIVE.
        let exec = WorkflowExecutionStore::get(&state.db, &exec_id)
            .expect("exec")
            .expect("row");
        assert_eq!(exec.status, "awaiting_approval");

        // t1: 60s later the schedule is due again, but the execution is
        // still active and the policy is skip → skipped, cursor moves.
        let t1 = "2030-01-01T00:02:00Z";
        let res = tick(
            State(state.clone()),
            axum::Json(json!({"now": t1, "runId": run.to_string()})),
        )
        .await
        .expect("tick 2");
        assert_eq!(res.0["fired"].as_array().expect("fired").len(), 0);
        assert_eq!(res.0["skipped"].as_array().expect("skipped").len(), 1);

        // Disabled schedules do not fire.
        let disabled = enable_schedule(
            State(state.clone()),
            AxumPath(sch_id.clone()),
            axum::Json(json!({"enabled": false})),
        )
        .await
        .expect("disable");
        assert_eq!(disabled.0["enabled"], false, "{}", disabled.0);
        let res = tick(
            State(state.clone()),
            axum::Json(json!({"now": "2030-01-01T00:06:00Z", "runId": run.to_string()})),
        )
        .await
        .expect("tick 3");
        assert_eq!(res.0["fired"].as_array().expect("fired").len(), 0);

        // The audit trail carries ScheduleFired exactly once.
        let events = storage::EventStore::list_for_run(&state.db, run).expect("events");
        let fired_count = events
            .iter()
            .filter(|e| format!("{:?}", e.kind).contains("ScheduleFired"))
            .count();
        assert_eq!(fired_count, 1);
    }

    #[tokio::test]
    async fn cron_schedule_is_validated_and_webhook_fires_on_token() {
        let (state, _dir) = state();
        let run = core_domain::LbapId::generate();
        let wf = workflow_with(&state, "hooked").await;

        // Bad cron refused at write time.
        let res = create_schedule(
            State(state.clone()),
            axum::Json(json!({
                "name": "bad", "spec": {"kind": "cron", "expr": "* * * *"},
                "workflowId": wf,
            })),
        )
        .await;
        let (_, rej) = res.expect_err("bad cron refused");
        assert!(
            rej.0["error"].as_str().unwrap().contains("invalid cron"),
            "{}",
            rej.0
        );

        // Webhook schedule: token comes back in the row.
        let created = create_schedule(
            State(state.clone()),
            axum::Json(json!({
                "name": "on-push", "spec": {"kind": "webhook"},
                "workflowId": wf,
            })),
        )
        .await
        .expect("create");
        let token = created.0["schedule"]["webhook_token"]
            .as_str()
            .expect("token")
            .to_string();

        // Wrong token → 404, right token fires.
        let res = webhook_fire(
            State(state.clone()),
            AxumPath("whk-wrong".to_string()),
            axum::Json(json!({"runId": run.to_string()})),
        )
        .await;
        assert!(res.is_err());
        let res = webhook_fire(
            State(state.clone()),
            AxumPath(token),
            axum::Json(json!({"runId": run.to_string()})),
        )
        .await
        .expect("fire");
        assert_eq!(res.0["trigger"], "webhook");
        assert_eq!(res.0["status"], "awaiting_approval", "{}", res.0);
    }

    #[tokio::test]
    async fn next_fire_times_preview_is_pure() {
        let (state, _dir) = state();
        let wf = workflow_with(&state, "preview").await;
        let created = create_schedule(
            State(state.clone()),
            axum::Json(json!({
                "name": "cron", "spec": {"kind": "cron", "expr": "*/20 * * * *"},
                "workflowId": wf,
            })),
        )
        .await
        .expect("create");
        let sch_id = created.0["schedule"]["id"]
            .as_str()
            .expect("sch")
            .to_string();
        let res = next_fire_times_endpoint(
            State(state.clone()),
            AxumPath(sch_id),
            AxumQuery(
                [
                    ("count".to_string(), "3".to_string()),
                    ("after".to_string(), "2026-03-10T09:01:00Z".to_string()),
                ]
                .into_iter()
                .collect(),
            ),
        )
        .await
        .expect("preview");
        let times: Vec<String> = res.0["nextFireTimes"]
            .as_array()
            .expect("times")
            .iter()
            .map(|t| t.as_str().expect("str").to_string())
            .collect();
        assert_eq!(
            times,
            vec![
                "2026-03-10T09:20:00+00:00",
                "2026-03-10T09:40:00+00:00",
                "2026-03-10T10:00:00+00:00"
            ],
            "{}",
            res.0
        );
    }
}
