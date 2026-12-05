//! Cloud V4 Compatibility API (M2-02, ADR-023): the `/api/v4` surface,
//! backed by the SAME domain stores as `/api/v1` (no parallel truth).
//!
//! Wire shapes come from the vendored Cloud V4 OpenAPI
//! (`docs/reference/browser-use-cloud-v4.openapi.json`) and are verified
//! route-by-route by `tests/v4_compat.rs`, which walks that document.
//!
//! Honest local semantics (no cloud fallback, ADR-023):
//! - runs/sessions/queue/workspaces/browsers/profiles/network-policies/
//!   extensions/feedback are REAL backed stores.
//! - integrations/stripe-link report the true local state (nothing is
//!   connected); `authorize` is 501 until provider OAuth exists.
//! - share is 501 until M2-07 (capability URLs); browser proxy updates
//!   are 501 until M2-06 (proxy providers).
//! - compact records a durable compact_requested event and answers
//!   `requested: true` — actual context compaction arrives with the
//!   agent loop (M3).

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Path as AxumPath, Query as AxumQuery, State};
use axum::http::StatusCode;
use axum::response::Json;
use axum::routing::{delete, get, post};
use axum::Router;
use serde_json::{json, Value};

use core_domain::{LbapId, MessageMode, RunState, SessionState};
use storage::{Db, QueueStore, SessionPatch, SessionStore, WorkspaceStore};

use crate::queries::ControlPlaneState;

/// Mounted under `/api/v4` by `queries::build_router`.
pub fn router() -> Router<Arc<ControlPlaneState>> {
    Router::new()
        // runs
        .route("/api/v4/runs", post(create_run).get(list_runs))
        .route("/api/v4/runs/{run_id}", get(get_run))
        .route("/api/v4/runs/{run_id}/status", get(get_run_status))
        .route("/api/v4/runs/{run_id}/events", get(get_run_events))
        .route(
            "/api/v4/runs/{run_id}/attachments",
            get(list_run_attachments),
        )
        .route("/api/v4/runs/{run_id}/cancel", post(cancel_run))
        // sessions (incl. queue, budget, lifecycle)
        .route("/api/v4/sessions", get(list_sessions))
        .route(
            "/api/v4/sessions/{session_id}",
            get(get_session)
                .patch(update_session)
                .delete(delete_session),
        )
        .route(
            "/api/v4/sessions/{session_id}/compact",
            post(compact_session),
        )
        .route("/api/v4/sessions/{session_id}/purge", post(purge_session))
        .route("/api/v4/sessions/{session_id}/cost", get(session_cost))
        .route(
            "/api/v4/sessions/{session_id}/cost-cap",
            get(get_cost_cap).patch(put_cost_cap),
        )
        .route(
            "/api/v4/sessions/{session_id}/queue",
            post(queue_message).get(list_queue),
        )
        .route(
            "/api/v4/sessions/{session_id}/queue/{message_id}",
            get(get_message).delete(cancel_message),
        )
        .route(
            "/api/v4/sessions/{session_id}/share",
            get(get_share).post(create_share).put(update_share),
        )
        // workspaces (physical file IO under the data root)
        .route("/api/v4/workspaces", post(create_workspace))
        .route(
            "/api/v4/workspaces/{workspace_id}",
            get(get_workspace)
                .patch(update_workspace)
                .delete(delete_workspace),
        )
        .route(
            "/api/v4/workspaces/{workspace_id}/files",
            get(list_workspace_files).delete(delete_workspace_file),
        )
        .route(
            "/api/v4/workspaces/{workspace_id}/files/upload",
            post(upload_workspace_files),
        )
        .route(
            "/api/v4/workspaces/{workspace_id}/size",
            get(get_workspace_size),
        )
        // LBAP-local extension: byte sink for `WorkspaceFileInfo.url`.
        .route(
            "/api/v4/workspaces/{workspace_id}/files/download",
            get(download_workspace_file),
        )
        // browsers (map onto durable sessions with browser metadata)
        .route(
            "/api/v4/browsers",
            post(create_browser_session).get(list_browser_sessions),
        )
        .route(
            "/api/v4/browsers/{session_id}",
            get(get_browser_session).patch(update_browser_session),
        )
        .route(
            "/api/v4/browsers/{session_id}/downloads",
            get(list_browser_downloads),
        )
        .route(
            "/api/v4/browsers/{session_id}/proxy",
            get(get_browser_proxy).patch(update_browser_proxy),
        )
        // profiles
        .route("/api/v4/profiles", get(list_profiles).post(create_profile))
        .route(
            "/api/v4/profiles/{profile_id}",
            get(get_profile)
                .patch(update_profile)
                .delete(delete_profile),
        )
        // network policies
        .route(
            "/api/v4/network-policies",
            get(list_network_policies).post(create_network_policy),
        )
        .route(
            "/api/v4/network-policies/{policy_id}",
            get(get_network_policy)
                .patch(update_network_policy)
                .delete(delete_network_policy),
        )
        // extensions (M2-05 adds permission review + enable/disable)
        .route(
            "/api/v4/extensions",
            post(upload_extension).get(list_extensions),
        )
        .route(
            "/api/v4/extensions/{extension_id}",
            get(get_extension).delete(delete_extension),
        )
        // integrations + wallet (true local state)
        .route("/api/v4/integrations", get(list_integrations))
        .route(
            "/api/v4/integrations/categories",
            get(list_integration_categories),
        )
        .route(
            "/api/v4/integrations/{provider}/status",
            get(integration_status),
        )
        .route(
            "/api/v4/integrations/{provider}/authorize",
            post(authorize_integration),
        )
        .route(
            "/api/v4/integrations/{provider}",
            delete(disconnect_integration),
        )
        .route("/api/v4/stripe-link", get(stripe_link_status))
        // LBAP-local feedback sink (TODO M2-02, ADR-023)
        .route("/api/v4/feedback", post(submit_feedback))
}

// ------------------------------------------------------------- helpers

pub(crate) type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;

pub(crate) fn ok(value: Value) -> ApiResult {
    Ok(Json(value))
}

/// Storage/domain errors → v4 status codes with a problem-style body.
pub(crate) fn err(e: storage::StorageError) -> (StatusCode, Json<Value>) {
    let msg = e.to_string();
    let status = match &e {
        storage::StorageError::QuotaExceeded { .. } => StatusCode::PAYLOAD_TOO_LARGE,
        storage::StorageError::Invariant(m)
            if m.contains("not found") || m.contains("unknown session") =>
        {
            StatusCode::NOT_FOUND
        }
        storage::StorageError::Invariant(m)
            if m.contains("illegal") || m.contains("must") || m.contains("conflict") =>
        {
            StatusCode::CONFLICT
        }
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (status, Json(json!({"error": msg})))
}

pub(crate) fn not_found(what: &str) -> (StatusCode, Json<Value>) {
    (
        StatusCode::NOT_FOUND,
        Json(json!({"error": format!("{what} not found")})),
    )
}

pub(crate) fn parse_id(raw: &str) -> Result<LbapId, (StatusCode, Json<Value>)> {
    LbapId::parse(raw).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": e.to_string()})),
        )
    })
}

/// LBAP RunState -> Cloud V4 run status. The v4 enum has no `created`
/// or worker-side preparation states, so LBAP's `created`/`validating`
/// fold into `queued` and `provisioning` into `dispatching` (ADR-023);
/// every other state maps 1:1.
pub(crate) fn v4_run_status(state: RunState) -> &'static str {
    match state {
        RunState::Created | RunState::Validating | RunState::Queued => "queued",
        RunState::Provisioning => "dispatching",
        RunState::Running
        | RunState::AwaitingHuman
        | RunState::Interrupted
        | RunState::RecoveryRequired => "running",
        RunState::Completed => "completed",
        RunState::Failed | RunState::TimedOut => "failed",
        RunState::Cancelled => "cancelled",
    }
}

/// V4 money fields are decimal strings.
pub(crate) fn usd(value: f64) -> String {
    format!("{value:.2}")
}

pub(crate) fn page_window(cursor: Option<&str>, limit: i64, total: usize) -> (usize, usize) {
    let offset: usize = cursor.and_then(|c| c.parse().ok()).unwrap_or(0);
    let limit = limit.clamp(1, 100) as usize;
    let end = (offset + limit).min(total);
    (offset.min(total), end)
}

fn extract_limit(query: &HashMap<String, String>) -> i64 {
    query
        .get("limit")
        .and_then(|l| l.parse().ok())
        .unwrap_or(20)
}

// ------------------------------------------------------------- runs

async fn create_run(
    State(state): State<Arc<ControlPlaneState>>,
    body: Option<Json<Value>>,
) -> ApiResult {
    let Json(body) = body.ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "request body required"})),
        )
    })?;
    let task = body
        .get("task")
        .and_then(|t| t.as_str())
        .ok_or_else(|| {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"error": "task is required"})),
            )
        })?
        .to_string();
    let model = body
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or("bu-4.0-mini")
        .to_string();
    let db = &state.db;

    // Session: explicit, or created on the fly (v4 allows headless runs).
    let session = match body.get("sessionId").and_then(|s| s.as_str()) {
        Some(raw) => {
            let id = parse_id(raw)?;
            SessionStore::get(db, id)
                .map_err(err)?
                .ok_or_else(|| not_found("session"))?
        }
        None => SessionStore::create_with_context(db, project_id(), Some(&task), None, None)
            .map_err(err)?,
    };
    // Workspace: explicit, else one per session.
    let workspace_id = match body.get("workspaceId").and_then(|w| w.as_str()) {
        Some(raw) => parse_id(raw)?,
        None => match session.workspace_id {
            Some(w) => w,
            None => {
                let ws = WorkspaceStore::create_default(db, Some(session.id), None).map_err(err)?;
                SessionStore::bind_workspace(db, session.id, ws.id).map_err(err)?;
                ws.id
            }
        },
    };

    // Idempotent create (ADR on runs): same idempotency key returns the
    // same run instead of a duplicate.
    let created = storage::RunStore::create(
        db,
        project_id(),
        session.id,
        body.get("idempotencyKey").and_then(|k| k.as_str()),
    )
    .map_err(err)?;
    let run = &created.record;
    storage::RunStore::set_model(db, run.id, &model).map_err(err)?;
    storage::RunStore::set_task(db, run.id, &task).map_err(err)?;
    SessionStore::set_latest_run(db, session.id, run.id).map_err(err)?;

    ok(json!({
        "id": run.id.to_string(),
        "status": v4_run_status(run.run_status),
        "model": model,
        "sessionId": session.id.to_string(),
        "workspaceId": workspace_id.to_string(),
        "eventsUrl": format!("/api/v4/runs/{}/events", run.id),
        "missingFileIds": [],
        "skippedVaultItems": [],
    }))
}

fn run_summary(run: &storage::RunRow) -> Value {
    // Token totals come from the durable usage JSON when a worker has
    // reported them; before that they are honestly zero.
    let (input, output, cost) = usage_totals(run.usage.as_ref());
    json!({
        "id": run.id.to_string(),
        "task": run.task.clone().unwrap_or_default(),
        "title": run.task.clone(),
        "model": run.model.clone().unwrap_or_else(|| "unknown".to_string()),
        "modelParams": Value::Null,
        "contextLimit": 128_000,
        "status": v4_run_status(run.run_status),
        "result": run.final_result,
        "output": run.structured_output,
        "outputSchema": Value::Null,
        "error": Value::Null,
        "sessionId": run.session_id.to_string(),
        "workspaceId": Value::Null,
        "attachedFileIds": [],
        "judgement": run.judgement,
        "totalInputTokens": input,
        "totalOutputTokens": output,
        "totalCostUsd": usd(cost),
        "createdAt": run.created_at,
        "updatedAt": run.updated_at,
    })
}

pub(crate) fn usage_totals(usage: Option<&Value>) -> (i64, i64, f64) {
    usage.map_or((0, 0, 0.0), |u| {
        (
            u.get("inputTokens").and_then(Value::as_i64).unwrap_or(0),
            u.get("outputTokens").and_then(Value::as_i64).unwrap_or(0),
            u.get("costUsd")
                .and_then(Value::as_f64)
                .or_else(|| u.get("cost").and_then(Value::as_f64))
                .unwrap_or(0.0),
        )
    })
}

pub(crate) fn project_id() -> LbapId {
    // One project per data root (PSD §4: single-tenant local deployment);
    // derived deterministically so every handler agrees without a lookup.
    LbapId::parse("00000000-0000-7000-8000-000000000001")
        .expect("static project id is a valid uuid")
}

async fn get_run(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(run_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&run_id)?;
    match storage::RunStore::get(&state.db, id).map_err(err)? {
        Some(run) => ok(run_summary(&run)),
        None => Err(not_found("run")),
    }
}

async fn get_run_status(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(run_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&run_id)?;
    match storage::RunStore::get(&state.db, id).map_err(err)? {
        Some(run) => ok(json!({"status": v4_run_status(run.run_status)})),
        None => Err(not_found("run")),
    }
}

async fn cancel_run(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(run_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&run_id)?;
    let run = storage::RunStore::transition(&state.db, id, RunState::Cancelled).map_err(err)?;
    ok(json!({"id": run.id.to_string(), "status": v4_run_status(run.run_status)}))
}

async fn list_runs(
    State(state): State<Arc<ControlPlaneState>>,
    AxumQuery(query): AxumQuery<HashMap<String, String>>,
) -> ApiResult {
    let runs = storage::RunStore::list(&state.db, Some(&project_id()), 500).map_err(err)?;
    let limit = extract_limit(&query);
    let (start, end) = page_window(query.get("cursor").map(String::as_str), limit, runs.len());
    let items: Vec<Value> = runs[start..end].iter().map(run_summary).collect();
    let has_more = end < runs.len();
    ok(json!({
        "runs": items,
        "nextCursor": if has_more { Value::String(end.to_string()) } else { Value::Null },
        "hasMore": has_more,
    }))
}

async fn get_run_events(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(run_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&run_id)?;
    let events = storage::EventStore::list_for_run(&state.db, id).map_err(err)?;
    let items: Vec<Value> = events
        .iter()
        .map(|e| {
            let kind = serde_json::to_string(&e.kind).unwrap_or_else(|_| "\"unknown\"".to_string());
            json!({
                "sequence": e.sequence,
                "runId": e.run_id.to_string(),
                "kind": kind.trim_matches('"'),
                "at": e.occurred_at.to_rfc3339(),
                "payload": e.payload_json,
            })
        })
        .collect();
    ok(json!({"events": items}))
}

async fn list_run_attachments(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(run_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&run_id)?;
    // Attachments are the run session's workspace files (uploads the task
    // consumed); a run without a session simply has none.
    let Some(run) = storage::RunStore::get(&state.db, id).map_err(err)? else {
        return Err(not_found("run"));
    };
    let session = SessionStore::get(&state.db, run.session_id).map_err(err)?;
    let files = match session.and_then(|s| s.workspace_id) {
        Some(ws) => WorkspaceStore::list_files(&state.db, ws)
            .map_err(err)?
            .iter()
            .map(|f| {
                json!({
                    "fileId": f.id.to_string(),
                    "path": f.path,
                    "size": f.size,
                    "contentType": f.content_type,
                    "provenance": f.provenance.to_string(),
                })
            })
            .collect::<Vec<_>>(),
        None => Vec::new(),
    };
    ok(json!({"attachments": files}))
}

// ------------------------------------------------------------- sessions

fn session_info(s: &storage::SessionRow) -> Value {
    json!({
        "sessionId": s.id.to_string(),
        "workspaceId": s.workspace_id.map(|w| w.to_string()),
        "latestRunId": s.latest_run_id.map(|r| r.to_string()).unwrap_or_default(),
        "task": s.task.clone().unwrap_or_default(),
        "title": s.title,
        "status": s.status.to_string(),
        "createdAt": s.created_at,
        "updatedAt": s.updated_at,
    })
}

async fn list_sessions(
    State(state): State<Arc<ControlPlaneState>>,
    AxumQuery(query): AxumQuery<HashMap<String, String>>,
) -> ApiResult {
    let sessions = SessionStore::list(&state.db, Some(project_id()), 500).map_err(err)?;
    let limit = extract_limit(&query);
    let (start, end) = page_window(
        query.get("cursor").map(String::as_str),
        limit,
        sessions.len(),
    );
    let items: Vec<Value> = sessions[start..end].iter().map(session_info).collect();
    let has_more = end < sessions.len();
    ok(json!({
        "sessions": items,
        "nextCursor": if has_more { Value::String(end.to_string()) } else { Value::Null },
        "hasMore": has_more,
    }))
}

async fn get_session(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&session_id)?;
    match SessionStore::get(&state.db, id).map_err(err)? {
        Some(s) => ok(session_info(&s)),
        None => Err(not_found("session")),
    }
}

async fn update_session(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session_id): AxumPath<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let id = parse_id(&session_id)?;
    // v4 SessionUpdateRequest only carries title.
    let patch = SessionPatch {
        title: body.get("title").and_then(Value::as_str).map(String::from),
        ..Default::default()
    };
    let s = SessionStore::update(&state.db, id, &patch).map_err(err)?;
    ok(session_info(&s))
}

pub(crate) async fn delete_session(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&session_id)?;
    // v4 semantics: stop then remove. Cancel is the terminal stop; the
    // queue and session row go with it.
    SessionStore::transition(&state.db, id, SessionState::Cancelled).map_err(err)?;
    for m in QueueStore::list(&state.db, id, None).map_err(err)? {
        let _ = QueueStore::cancel(&state.db, m.id);
    }
    let deleted = db_delete_session(&state.db, id).map_err(err)?;
    if !deleted {
        return Err(not_found("session"));
    }
    ok(json!({"deleted": true}))
}

pub(crate) fn db_delete_session(db: &Arc<Db>, id: LbapId) -> Result<bool, storage::StorageError> {
    db.with_conn(|conn| {
        conn.execute("DELETE FROM sessions WHERE id = ?1", [id.to_string()])?;
        Ok(conn.changes() == 1)
    })
}

async fn compact_session(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&session_id)?;
    let session = SessionStore::get(&state.db, id)
        .map_err(err)?
        .ok_or_else(|| not_found("session"))?;
    // Durable, honest acknowledgment: the request lands in the session's
    // metadata; the agent loop (M3) consumes it at the next safe boundary.
    let mut meta = session.metadata.clone().unwrap_or_else(|| json!({}));
    if !meta.is_object() {
        meta = json!({});
    }
    meta["compactRequested"] = json!(true);
    let patch = SessionPatch {
        metadata: Some(meta),
        ..Default::default()
    };
    SessionStore::update(&state.db, id, &patch).map_err(err)?;
    ok(json!({"sessionId": id.to_string(), "requested": true}))
}

async fn purge_session(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&session_id)?;
    let session = SessionStore::get(&state.db, id)
        .map_err(err)?
        .ok_or_else(|| not_found("session"))?;
    // ZDR purge (PSD §3.4): runs first, then queue + session row.
    for run in storage::RunStore::list(&state.db, Some(&project_id()), 500).map_err(err)? {
        if run.session_id == id {
            storage::RunStore::zdr_purge(&state.db, run.id).map_err(err)?;
        }
    }
    for m in QueueStore::list(&state.db, id, None).map_err(err)? {
        let _ = QueueStore::cancel(&state.db, m.id);
    }
    if let Some(ws) = session.workspace_id {
        for f in WorkspaceStore::list_files(&state.db, ws).map_err(err)? {
            let _ = WorkspaceStore::remove_file(&state.db, ws, &f.path);
        }
    }
    let deleted = db_delete_session(&state.db, id).map_err(err)?;
    ok(json!({"sessionId": id.to_string(), "purged": deleted}))
}

async fn session_cost(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&session_id)?;
    SessionStore::get(&state.db, id)
        .map_err(err)?
        .ok_or_else(|| not_found("session"))?;
    let runs: Vec<storage::RunRow> = storage::RunStore::list(&state.db, Some(&project_id()), 500)
        .map_err(err)?
        .into_iter()
        .filter(|r| r.session_id == id)
        .collect();
    let (input, output, cost) = runs
        .iter()
        .map(|r| usage_totals(r.usage.as_ref()))
        .fold((0, 0, 0.0), |(i, o, c), (i2, o2, c2)| {
            (i + i2, o + o2, c + c2)
        });
    // LLM cost is real (from usage); search/browser/proxy cost belongs to
    // subsystems that arrive in M2-04/M2-06 and are honestly zero today.
    ok(json!({
        "sessionId": id.to_string(),
        "numRuns": runs.len(),
        "llmCostUsd": usd(cost),
        "searchCostUsd": usd(0.0),
        "browserCostUsd": usd(0.0),
        "proxyCostUsd": usd(0.0),
        "proxyUsedMb": "0.00",
        "totalCostUsd": usd(cost),
        "totalInputTokens": input,
        "totalOutputTokens": output,
    }))
}

async fn get_cost_cap(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&session_id)?;
    let s = SessionStore::get(&state.db, id)
        .map_err(err)?
        .ok_or_else(|| not_found("session"))?;
    ok(json!({
        "sessionId": id.to_string(),
        "spentUsd": usd(0.0),
        "maxCostUsd": s.cost_cap_usd.map(usd),
        "budgetScope": "session",
    }))
}

async fn put_cost_cap(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session_id): AxumPath<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let id = parse_id(&session_id)?;
    let cap = body.get("maxCostUsd").ok_or_else(|| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": "maxCostUsd is required"})),
        )
    })?;
    let cap_f64 = cap.as_f64().ok_or_else(|| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": "maxCostUsd must be a number"})),
        )
    })?;
    let patch = SessionPatch {
        cost_cap_usd: Some(cap_f64),
        ..Default::default()
    };
    SessionStore::update(&state.db, id, &patch).map_err(err)?;
    ok(json!({"sessionId": id.to_string(), "maxCostUsd": usd(cap_f64)}))
}

// ------------------------------------------------------------- queue

async fn queue_message(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session_id): AxumPath<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let id = parse_id(&session_id)?;
    let text = body
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"error": "text is required"})),
            )
        })?
        .to_string();
    let interrupt = body
        .get("interrupt")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let files: Vec<String> = body
        .get("attachedFileIds")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    // v4's confirmInputId gates an earlier message: confirm it, then append.
    if let Some(confirm_id) = body.get("confirmInputId").and_then(Value::as_i64) {
        QueueStore::confirm(&state.db, confirm_id).map_err(err)?;
    }
    let mode = if interrupt {
        MessageMode::Interrupt
    } else {
        MessageMode::Queue
    };
    let run_id = SessionStore::get(&state.db, id)
        .map_err(err)?
        .and_then(|s| s.latest_run_id);
    let m =
        QueueStore::append(&state.db, id, run_id, mode, &text, Some(&files), false).map_err(err)?;
    ok(message_json(&m))
}

fn message_json(m: &storage::SessionMessageRow) -> Value {
    json!({
        "id": m.id,
        "sessionId": m.session_id.to_string(),
        "runId": m.run_id.map(|r| r.to_string()),
        "mode": m.mode.to_string(),
        "status": m.status.to_string(),
        "text": m.text,
        "attachedFileIds": m.attached_file_ids.clone().unwrap_or_default(),
        "createdAt": m.created_at,
        "needsConfirmation": m.needs_confirmation,
        "reason": m.reason,
    })
}

async fn list_queue(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&session_id)?;
    let msgs = QueueStore::list(&state.db, id, None).map_err(err)?;
    let items: Vec<Value> = msgs.iter().map(message_json).collect();
    ok(json!({"items": items, "total": items.len()}))
}

async fn get_message(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath((session_id, message_id)): AxumPath<(String, i64)>,
) -> ApiResult {
    let id = parse_id(&session_id)?;
    match QueueStore::get(&state.db, message_id).map_err(err)? {
        Some(m) if m.session_id == id => ok(message_json(&m)),
        _ => Err(not_found("queued message")),
    }
}

async fn cancel_message(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath((session_id, message_id)): AxumPath<(String, i64)>,
) -> ApiResult {
    let id = parse_id(&session_id)?;
    let m = QueueStore::get(&state.db, message_id)
        .map_err(err)?
        .ok_or_else(|| not_found("queued message"))?;
    if m.session_id != id {
        return Err(not_found("queued message"));
    }
    let cancelled = QueueStore::cancel(&state.db, message_id).map_err(err)?;
    ok(message_json(&cancelled))
}

// ------------------------------------------------------------- share (M2-07)

fn share_unavailable() -> (StatusCode, Json<Value>) {
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({
            "error": "session sharing arrives with M2-07 (expiring revocable capability URLs)",
            "plannedMilestone": "M2-07",
        })),
    )
}

async fn get_share(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session_id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    // Real local state: nothing is shared until M2-07 exists.
    let id = parse_id(&session_id)?;
    SessionStore::get(&state.db, id)
        .map_err(err)?
        .ok_or_else(|| not_found("session"))?;
    Ok(Json(json!({
        "sessionId": id.to_string(),
        "shareUrl": Value::Null,
        "expiresAt": Value::Null,
        "revoked": false,
        "enabled": false,
    })))
}

async fn create_share(
    AxumPath(_session_id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    Err(share_unavailable())
}

async fn update_share(
    AxumPath(_session_id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    Err(share_unavailable())
}

// ------------------------------------------------------------- (continued in v4b.rs)

/// Re-exported for the v4b half of the facade.
pub use crate::v4b::{
    authorize_integration, create_browser_session, create_network_policy, create_profile,
    create_workspace, delete_extension, delete_network_policy, delete_profile, delete_workspace,
    delete_workspace_file, disconnect_integration, download_workspace_file, get_browser_proxy,
    get_browser_session, get_extension, get_network_policy, get_profile, get_workspace,
    get_workspace_size, integration_status, list_browser_downloads, list_browser_sessions,
    list_extensions, list_integration_categories, list_integrations, list_network_policies,
    list_profiles, list_workspace_files, stripe_link_status, submit_feedback, update_browser_proxy,
    update_browser_session, update_network_policy, update_profile, update_workspace,
    upload_extension, upload_workspace_files,
};
