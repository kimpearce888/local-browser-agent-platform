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
//! - share (capability URLs, M2-07) and browser proxy updates (M2-06
//!   proxy providers) are implemented and REAL backed stores.
//! - compact records a durable compact_requested event and answers
//!   `requested: true` — actual context compaction arrives with the
//!   agent loop (M3).

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Path as AxumPath, Query as AxumQuery, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Json;
use axum::routing::{delete, get, post, put};
use axum::Router;
use serde_json::{json, Value};

use crate::v4b::put_workspace_object;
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
            get(get_share)
                .post(create_share)
                .put(update_share)
                .delete(revoke_share),
        )
        .route(
            // M2-07 (ADR-028): the capability URL itself — an HTML page
            // the token grants, plus the JSON it consumes. Local-only,
            // not part of the vendored surface.
            "/api/v4/share/{share_token}",
            get(share_capability_page),
        )
        .route(
            "/api/v4/share/{share_token}/session",
            get(share_capability_session),
        )
        // workspaces (physical file IO under the data root)
        .route(
            "/api/v4/workspaces",
            post(create_workspace).get(crate::v4b::list_workspaces),
        )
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
        // LBAP-local presign transport (ADR-024): the byte target of the
        // `uploadUrl` returned by the JSON presign flow.
        .route(
            "/api/v4/workspaces/{workspace_id}/files/object/{stored_name}",
            put(put_workspace_object),
        )
        // LBAP-local extension: byte sink for `WorkspaceFileInfo.url`.
        .route(
            "/api/v4/workspaces/{workspace_id}/files/download",
            get(download_workspace_file),
        )
        // M11-02: per-file download by ROW id (the Files pane icon) and
        // the whole-workspace ZIP (`Download all`).
        .route(
            "/api/v4/workspaces/{workspace_id}/files/{file_id}/download",
            get(crate::v4b::download_workspace_file_by_id),
        )
        .route(
            "/api/v4/workspaces/{workspace_id}/archive.zip",
            get(crate::v4b::download_workspace_archive),
        )
        // M11-02: the Studio provider registry + qualification.
        .route(
            "/api/v1/providers",
            get(crate::providers::list_providers).post(crate::providers::upsert_provider),
        )
        .route(
            "/api/v1/providers/{id}",
            delete(crate::providers::delete_provider),
        )
        .route(
            "/api/v1/providers/{id}/qualify",
            post(crate::providers::qualify_provider),
        )
        .route(
            "/api/v1/providers/models",
            get(crate::providers::aggregate_models),
        )
        // M11-02: the locally-scoped API key for SDK/CLI/MCP quick access.
        .route(
            "/api/v1/local-api-key",
            get(crate::providers::get_local_api_key),
        )
        .route(
            "/api/v1/local-api-key/rotate",
            post(crate::providers::rotate_local_api_key),
        )
        // M12-03: zero-terminal first-run auto-provisioner (desktop).
        .route(
            "/api/v1/runtime/status",
            get(crate::runtime::runtime_status),
        )
        .route(
            "/api/v1/runtime/bootstrap",
            post(crate::runtime::runtime_bootstrap),
        )
        // M11-02: the multi-turn chat timeline (Studio center pane).
        .route(
            "/api/v4/sessions/{session_id}/timeline",
            get(crate::providers::session_timeline),
        )
        // M11 audit: resolve (or lazily bind) the session workspace — the
        // composer paperclip uploads here before the first run exists.
        .route(
            "/api/v4/sessions/{session_id}/workspace",
            post(crate::v4b::session_workspace_route),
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
        // M7-04 (ADR-060): proxy provider registry + health checks.
        .route(
            "/api/v4/proxies/providers",
            get(list_proxy_providers).post(create_proxy_provider),
        )
        .route(
            "/api/v4/proxies/providers/{provider_id}",
            axum::routing::patch(update_proxy_provider).delete(delete_proxy_provider),
        )
        .route(
            "/api/v4/proxies/providers/{provider_id}/health",
            axum::routing::post(check_proxy_provider_health),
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
            get(get_extension)
                .patch(update_extension)
                .delete(delete_extension),
        )
        // M7-07 (ADR-062): the stealth backend descriptor — HONEST
        // origin + capabilities, never claiming stock = stealth fork.
        .route("/api/v4/stealth", get(crate::v4b::stealth_status))
        // M7-06 (ADR-061): signed outbound webhooks + delivery ledger.
        .route(
            "/api/v4/webhooks",
            get(crate::webhooks::list_webhooks).post(crate::webhooks::create_webhook),
        )
        .route(
            "/api/v4/webhooks/{webhook_id}",
            axum::routing::patch(crate::webhooks::update_webhook)
                .delete(crate::webhooks::delete_webhook),
        )
        .route(
            "/api/v4/webhooks/{webhook_id}/deliveries",
            get(crate::webhooks::list_webhook_deliveries),
        )
        .route(
            "/api/v4/webhooks/{webhook_id}/test",
            axum::routing::post(crate::webhooks::test_webhook),
        )
        // integrations + wallet (true local state)
        .route("/api/v4/integrations", get(list_integrations))
        .route(
            "/api/v4/integrations/categories",
            get(list_integration_categories),
        )
        .route(
            "/api/v4/integrations/{provider}/status",
            get(crate::integrations_oauth::integration_status_v2),
        )
        .route(
            "/api/v4/integrations/{provider}/authorize",
            post(crate::integrations_oauth::authorize_integration),
        )
        // M7-06 (ADR-061): the OAuth2 redirect target + refresh +
        // disconnect are REAL now (see ADR-061 for the honest env
        // configuration contract).
        .route(
            "/api/v4/integrations/{provider}/callback",
            get(crate::integrations_oauth::callback_integration),
        )
        .route(
            "/api/v4/integrations/{provider}/refresh",
            post(crate::integrations_oauth::refresh_integration),
        )
        .route(
            "/api/v4/integrations/{provider}/disconnect",
            post(crate::integrations_oauth::disconnect_integration_v2),
        )
        .route(
            "/api/v4/integrations/{provider}",
            // M7-06: the SDK client disconnects via DELETE — same real
            // handler (revoke + vault wipe), no 409 stub.
            delete(crate::integrations_oauth::disconnect_integration_v2),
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

pub(crate) fn bad_request_pub(msg: &str) -> (StatusCode, Json<Value>) {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": msg })))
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
/// Cost fields are dollar-amount strings per the vendored document; four
/// decimals so real sub-cent LLM usage (e.g. 0.0042) survives instead of
/// collapsing to "0.00".
pub(crate) fn usd(value: f64) -> String {
    format!("{value:.4}")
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
    // M2-09 (ADR-030): local extension — `skills` names every registry
    // skill this run must load. Unknown names are a 400 listing them;
    // the facade never pretends a skill exists.
    let mut skill_names: Vec<String> = Vec::new();
    if let Some(raw) = body.get("skills").and_then(Value::as_array) {
        for entry in raw {
            let Some(name) = entry.as_str() else {
                return Err((
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": "skills entries must be strings"})),
                ));
            };
            if !crate::skills::valid_name(name) {
                return Err((
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": format!("invalid skill name '{name}'")})),
                ));
            }
            let dir = state.config.data_root.join("skills").join(name);
            if !dir.join("SKILL.md").is_file() {
                return Err((
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": format!("unknown skill '{name}'")})),
                ));
            }
            skill_names.push(name.to_string());
        }
    }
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
    // Attachment resolution: every attachedFileIds entry must name a real
    // file row in the run's workspace; unknown ids surface in
    // `missingFileIds` (v4 soft warning, never a silent lie). M13-03
    // (D11): the RESOLVED workspace-relative paths ride into the worker
    // (LBAP_ATTACHED_FILES_JSON) — previously they were validated and
    // then dropped on the floor.
    let mut missing_file_ids: Vec<String> = Vec::new();
    let mut attached_files: Vec<String> = Vec::new();
    if let Some(ids) = body.get("attachedFileIds").and_then(Value::as_array) {
        for raw in ids {
            if let Some(raw) = raw.as_str() {
                let fid = LbapId::parse(raw).map_err(|e| {
                    (
                        StatusCode::BAD_REQUEST,
                        Json(json!({"error": format!("attachedFileIds: {e}")})),
                    )
                })?;
                match WorkspaceStore::get_file_by_id(db, workspace_id, fid).map_err(err)? {
                    Some(row) => attached_files.push(row.path.clone()),
                    None => missing_file_ids.push(raw.to_string()),
                }
            } else {
                missing_file_ids.push(raw.to_string());
            }
        }
    }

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
    if !skill_names.is_empty() {
        storage::RunStore::set_skills(db, run.id, &skill_names).map_err(err)?;
    }
    SessionStore::set_latest_run(db, session.id, run.id).map_err(err)?;
    // The API layer records the event it just caused (workers append their
    // own later): run.created is the SDK's poll anchor.
    storage::EventStore::append_for_run(
        db,
        run.id,
        core_domain::EventKind::RunCreated,
        json!({"task": task, "model": model, "sessionId": session.id.to_string()}),
    )
    .map_err(err)?;

    // M7-01 (ADR-057): when the real worker runtime is installed, drive
    // the run in the background — the 201 still returns `queued` (the
    // SDK poll contract); events/usage/verdict stream in over IPC.
    if let Some(worker) = state.browser_rt.worker() {
        let drive_state = Arc::clone(&state);
        let drive_worker = Arc::clone(&worker);
        let drive_model = model.clone();
        let drive_skills = skill_names.clone();
        let drive_run_id = run.id;
        let drive_session = session.id;
        let drive_idem = body
            .get("idempotencyKey")
            .and_then(Value::as_str)
            .map(String::from);
        let drive_output_schema = body.get("outputSchema").cloned();
        // M10-03: honor a requested profileId (throwaway only when absent).
        let drive_profile_id = body
            .get("profileId")
            .and_then(Value::as_str)
            .and_then(|raw| crate::v4::parse_id(raw).ok());
        // M13-03 (D10): per-run Vision / Independent-Judge overrides —
        // the composer's toggles finally reach the worker.
        let drive_use_vision = body.get("useVision").and_then(Value::as_bool);
        let drive_independent_judge = body.get("independentJudge").and_then(Value::as_bool);
        // M13-03 (D11): the resolved attachment paths move into the drive.
        let drive_attached_files = attached_files;
        tokio::spawn(async move {
            // M10-02: resolve the provider BEFORE driving (a resolution
            // failure force-fails the run with the HONEST reason — the
            // run never hangs queued behind a bad spec). The slot
            // scheduler permit (RAII) is held across the whole drive.
            // M11-02: the composer's EXACT providerId wins — the registry
            // row (base URL, dialect, vault bearer) is the source of
            // truth; env discovery is only the fallback.
            let registry_row = body
                .get("providerId")
                .and_then(Value::as_str)
                .and_then(|pid| {
                    storage::ProviderRegistry::get(&drive_state.db, pid)
                        .ok()
                        .flatten()
                });
            let (provider_id, spec) = if let Some(row) = registry_row {
                let resolved = crate::runner::resolve_registry_provider(
                    &row,
                    Some(&drive_state.secrets),
                    &drive_model,
                )
                .await;
                match resolved {
                    Ok(pair) => pair,
                    Err(reason) => {
                        crate::runner::force_fail(&drive_state.db, drive_run_id, &reason).ok();
                        return;
                    }
                }
            } else {
                match crate::runner::resolve_provider(
                    &drive_state.config,
                    Some(&drive_state.secrets),
                    &drive_model,
                )
                .await
                {
                    Ok(resolved) => resolved,
                    Err(what) => {
                        eprintln!("lbap: run {drive_run_id} provider resolution failed: {what}");
                        let _ = crate::runner::force_fail(
                            &drive_state.db,
                            drive_run_id,
                            &format!("provider resolution failed: {what}"),
                        );
                        return;
                    }
                }
            };
            let scheduler = drive_state.slot_scheduler.get().cloned();
            // Acquire BEFORE the drive: turns against one
            // (provider, model) queue here by design (local servers
            // serve one turn at a time — SlotSchedulerConfig).
            let _permit = match &scheduler {
                Some(sched) => Some(sched.acquire(&provider_id, &drive_model).await),
                None => None, // test states without a scheduler: honest skip
            };
            let drive = crate::runner::DriveRequest {
                run_id: drive_run_id,
                task: task.clone(),
                model: drive_model,
                session_id: drive_session,
                idempotency_key: drive_idem,
                skills: drive_skills,
                model_spec_json: spec.to_string(),
                provider_id,
                output_schema: drive_output_schema,
                profile_id: drive_profile_id,
                // M13-03 (D10): the composer's per-run choices ride all
                // the way into the worker env.
                use_vision: drive_use_vision,
                independent_judge: drive_independent_judge,
                // M13-03 (D11): resolved workspace-relative attachment
                // paths — the worker announces them as an event and
                // surfaces them in the first turn's prompt.
                attached_files: drive_attached_files,
            };
            if let Err(what) = drive_worker.drive_run(drive_state, drive, Vec::new()).await {
                eprintln!("lbap: run drive failed: {what}");
            }
        });
    }

    ok(json!({
        "id": run.id.to_string(),
        "status": v4_run_status(run.run_status),
        "model": model,
        "sessionId": session.id.to_string(),
        "workspaceId": workspace_id.to_string(),
        "eventsUrl": format!("/api/v4/runs/{}/events", run.id),
        "missingFileIds": missing_file_ids,
        "skippedVaultItems": [],
        "skills": skill_names,
    }))
}

fn run_summary(run: &storage::RunRow, skills: Option<&[String]>) -> Value {
    // Token totals come from the durable usage JSON when a worker has
    // reported them; before that they are honestly zero.
    let (input, output, cost) = usage_totals(run.usage.as_ref());
    let skills_json = match skills {
        None | Some(&[]) => Value::Null,
        Some(names) => json!(names),
    };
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
        "judgement": run.judgement,
        "outputSchema": Value::Null,
        "error": Value::Null,
        "sessionId": run.session_id.to_string(),
        "workspaceId": Value::Null,
        "attachedFileIds": [],
        "judgement": run.judgement,
        "totalInputTokens": input,
        "totalOutputTokens": output,
        "totalCostUsd": usd(cost),
        "skills": skills_json,
        "createdAt": run.created_at,
        "updatedAt": run.updated_at,
    })
}

pub(crate) fn usage_totals(usage: Option<&Value>) -> (i64, i64, f64) {
    usage.map_or((0, 0, 0.0), |u| {
        (
            u.get("inputTokens").and_then(Value::as_i64).unwrap_or(0),
            u.get("outputTokens").and_then(Value::as_i64).unwrap_or(0),
            // ADR-025: cost is ONLY the worker-reported costUsd (computed
            // by genai-prices inside browser-use when the backend price is
            // known). The facade never invents a per-token price, so an
            // unknown price stays honestly 0.0 while token totals still
            // aggregate.
            u.get("costUsd").and_then(Value::as_f64).unwrap_or(0.0),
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
        Some(run) => {
            let skills = storage::RunStore::skills(&state.db, run.id).map_err(err)?;
            ok(run_summary(&run, skills.as_deref()))
        }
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
    storage::EventStore::append_for_run(
        &state.db,
        id,
        core_domain::EventKind::RunStateChanged,
        json!({"to": "cancelled", "via": "api"}),
    )
    .map_err(err)?;
    // M7-01 (ADR-057): a live worker process group dies with the cancel;
    // its serve loop then ends and run_done is a no-op on the same
    // terminal state.
    if let Some(worker) = state.browser_rt.worker() {
        let _signalled = worker.cancel(&id.to_string());
        let _ = _signalled;
    }
    // v4 contract: cancel returns the full RunSummary (the SDK validates it).
    let skills = storage::RunStore::skills(&state.db, run.id).map_err(err)?;
    ok(run_summary(&run, skills.as_deref()))
}

async fn list_runs(
    State(state): State<Arc<ControlPlaneState>>,
    AxumQuery(query): AxumQuery<HashMap<String, String>>,
) -> ApiResult {
    let session_filter = match query.get("sessionId") {
        Some(raw) => Some(parse_id(raw)?),
        None => None,
    };
    let mut runs = storage::RunStore::list(&state.db, Some(&project_id()), 500).map_err(err)?;
    if let Some(sid) = session_filter {
        runs.retain(|r| r.session_id == sid);
    }
    let limit = extract_limit(&query);
    let (start, end) = page_window(query.get("cursor").map(String::as_str), limit, runs.len());
    let items: Vec<Value> = runs[start..end]
        .iter()
        .map(|r| {
            // List view: skills per run cost a lookup each; the durable
            // column read is one indexed query, honest over pretending.
            let skills = storage::RunStore::skills(&state.db, r.id).ok().flatten();
            run_summary(r, skills.as_deref())
        })
        .collect();
    let has_more = end < runs.len();
    ok(json!({
        "runs": items,
        "nextCursor": if has_more { Value::String(end.to_string()) } else { Value::Null },
        "hasMore": has_more,
    }))
}

/// LBAP event kinds -> Cloud V4 dot-form event types. Terminal states map
/// to the exact types `runs.wait_for_event` polls for; everything else
/// becomes its dotted kind.
fn v4_event_type(kind: &core_domain::EventKind, payload: &Value) -> String {
    let kind_str = serde_json::to_string(kind)
        .unwrap_or_else(|_| "\"unknown\"".to_string())
        .trim_matches('"')
        .to_string();
    if kind_str == "run_state_changed" {
        return match payload.get("to").and_then(Value::as_str) {
            Some("completed") => "run.completed".to_string(),
            Some("failed") | Some("timed_out") => "run.failed".to_string(),
            Some("cancelled") => "run.cancelled".to_string(),
            _ => "run.state_changed".to_string(),
        };
    }
    if kind_str == "run_created" {
        return "run.created".to_string();
    }
    kind_str.replace('_', ".")
}

async fn get_run_events(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(run_id): AxumPath<String>,
    AxumQuery(query): AxumQuery<HashMap<String, String>>,
) -> ApiResult {
    let id = parse_id(&run_id)?;
    let after: i64 = query.get("after").and_then(|a| a.parse().ok()).unwrap_or(0);
    let limit: usize = query
        .get("limit")
        .and_then(|l| l.parse().ok())
        .unwrap_or(100)
        .clamp(1, 1000);
    let all = storage::EventStore::list_for_run(&state.db, id).map_err(err)?;
    let window: Vec<_> = all
        .iter()
        .filter(|e| e.sequence > after)
        .take(limit)
        .collect();
    let last = window.last().map(|e| e.sequence);
    let items: Vec<Value> = window
        .iter()
        .map(|e| {
            let data = match &e.payload_json {
                Value::Object(map) => Value::Object(map.clone()),
                Value::Null => json!({}),
                other => json!({ "value": other }),
            };
            json!({
                "runId": e.run_id.to_string(),
                "id": e.sequence,
                "ts": e.occurred_at.to_rfc3339(),
                "type": v4_event_type(&e.kind, &e.payload_json),
                "data": data,
            })
        })
        .collect();
    let has_more = all.iter().filter(|e| e.sequence > after).count() > items.len();
    ok(json!({
        "events": items,
        "nextAfter": if has_more { Value::from(last.unwrap_or(after)) } else { Value::Null },
        "hasMore": has_more,
    }))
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
                    "id": f.id.to_string(),
                    "name": f.path.rsplit('/').next().unwrap_or(&f.path),
                    "contentType": f.content_type.clone().unwrap_or_else(|| "application/octet-stream".to_string()),
                    "sizeBytes": f.size,
                    "status": "uploaded",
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
    SessionStore::get(&state.db, id)
        .map_err(err)?
        .ok_or_else(|| not_found("session"))?;
    // v4 semantics: stop then remove. The full cascade deletes message
    // rows, runs (ZDR) and finally the session row — FK-safe order.
    SessionStore::transition(&state.db, id, SessionState::Cancelled).map_err(err)?;
    cascade_delete_session(&state, id)?;
    ok(json!({"deleted": true}))
}

/// FK-safe session removal: messages -> runs (ZDR) -> session row.
fn cascade_delete_session(
    state: &Arc<ControlPlaneState>,
    id: LbapId,
) -> Result<(), (StatusCode, Json<Value>)> {
    QueueStore::delete_all_for_session(&state.db, id).map_err(err)?;
    // M2-07: a purged session's capability URL must stop resolving.
    storage::ShareStore::delete_for_session(&state.db, id).map_err(err)?;
    // M2-08: challenge reports go with the session (ZDR cascade).
    crate::challenge::cascade_purge(state, id);
    for run in storage::RunStore::list(&state.db, Some(&project_id()), 500).map_err(err)? {
        if run.session_id == id {
            storage::RunStore::zdr_purge(&state.db, run.id).map_err(err)?;
        }
    }
    db_delete_session(&state.db, id).map_err(err)?;
    Ok(())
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
    cascade_delete_session(&state, id)?;
    if let Some(ws) = session.workspace_id {
        for f in WorkspaceStore::list_files(&state.db, ws).map_err(err)? {
            let _ = WorkspaceStore::remove_file(&state.db, ws, &f.path);
        }
    }
    ok(json!({"sessionId": id.to_string(), "purged": true}))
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

// ------------------------------------------------------------- share (M2-07, ADR-028)

/// The v4 `SessionShareInfo` view: exactly the 7 schema fields (camelCase),
/// `isActive` reported as READ-TIME truth (an expired link is not active).
fn share_view(row: &storage::ShareRow, host: &str) -> Value {
    json!({
        "id": row.id.to_string(),
        "shareToken": row.share_token,
        "sessionId": row.session_id.to_string(),
        "isActive": row.effectively_active(chrono::Utc::now()),
        "viewCount": row.view_count,
        "createdAt": row.created_at,
        "shareUrl": format!("http://{host}/api/v4/share/{}", row.share_token),
    })
}

fn host_from_headers(headers: &axum::http::HeaderMap) -> String {
    headers
        .get(axum::http::header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("127.0.0.1")
        .to_string()
}

async fn get_share(
    State(state): State<Arc<ControlPlaneState>>,
    headers: axum::http::HeaderMap,
    AxumPath(session_id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let id = parse_id(&session_id)?;
    SessionStore::get(&state.db, id)
        .map_err(err)?
        .ok_or_else(|| not_found("session"))?;
    // v4 contract (SessionShareInfo | null): never shared = null, which
    // the SDK maps to `None` ("never shared"). Honest local state.
    match storage::ShareStore::get_by_session(&state.db, id).map_err(err)? {
        None => Ok(Json(Value::Null)),
        Some(row) => Ok(Json(share_view(&row, &host_from_headers(&headers)))),
    }
}

/// POST = enable/re-enable. The SDK contract says the token is REUSED
/// when one exists, so this is a durable upsert (fresh TTL window).
async fn create_share(
    State(state): State<Arc<ControlPlaneState>>,
    headers: axum::http::HeaderMap,
    AxumPath(session_id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let id = parse_id(&session_id)?;
    SessionStore::get(&state.db, id)
        .map_err(err)?
        .ok_or_else(|| not_found("session"))?;
    let row = storage::ShareStore::create_or_enable(&state.db, id, state.config.share_ttl_secs)
        .map_err(err)?;
    Ok(Json(share_view(&row, &host_from_headers(&headers))))
}

/// PUT = flip the capability on/off. Off is a durable revoke; on is a
/// re-grant (fresh TTL). Sharing must exist first — the cloud contract
/// answers 404 for a never-created share.
async fn update_share(
    State(state): State<Arc<ControlPlaneState>>,
    headers: axum::http::HeaderMap,
    AxumPath(session_id): AxumPath<String>,
    body: Option<Json<Value>>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let id = parse_id(&session_id)?;
    SessionStore::get(&state.db, id)
        .map_err(err)?
        .ok_or_else(|| not_found("session"))?;
    let Json(body) = body.unwrap_or(Json(json!({})));
    let is_active = body
        .get("isActive")
        .and_then(|v| v.as_bool())
        .ok_or_else(|| {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"detail": "isActive (bool) is required"})),
            )
        })?;
    // 404 honestly when the session was never shared.
    if storage::ShareStore::get_by_session(&state.db, id)
        .map_err(err)?
        .is_none()
    {
        return Err(not_found("session share"));
    }
    let row =
        storage::ShareStore::set_active(&state.db, id, is_active, state.config.share_ttl_secs)
            .map_err(err)?;
    Ok(Json(share_view(&row, &host_from_headers(&headers))))
}

/// DELETE = durable revoke (same truth as PUT isActive=false): the
/// capability URL answers 404 from that moment on. The Studio's Share
/// popover Revoke button calls exactly this verb.
async fn revoke_share(
    State(state): State<Arc<ControlPlaneState>>,
    headers: axum::http::HeaderMap,
    AxumPath(session_id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let id = parse_id(&session_id)?;
    SessionStore::get(&state.db, id)
        .map_err(err)?
        .ok_or_else(|| not_found("session"))?;
    // 404 honestly when the session was never shared.
    if storage::ShareStore::get_by_session(&state.db, id)
        .map_err(err)?
        .is_none()
    {
        return Err(not_found("session share"));
    }
    let row = storage::ShareStore::set_active(&state.db, id, false, state.config.share_ttl_secs)
        .map_err(err)?;
    Ok(Json(share_view(&row, &host_from_headers(&headers))))
}

/// The capability URL: token-only access to a session page. 404 when the
/// token is unknown, revoked or past its expiry — the read-time truth.
async fn share_capability_page(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(share_token): AxumPath<String>,
) -> impl IntoResponse {
    let row = storage::ShareStore::get_by_token(&state.db, &share_token)
        .ok()
        .flatten();
    let now = chrono::Utc::now();
    match row {
        Some(row) if row.effectively_active(now) => {
            let _ = storage::ShareStore::increment_views(&state.db, &row.share_token);
            axum::response::Html(share_page_html(&share_token)).into_response()
        }
        _ => (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": "share link is not available (unknown, revoked or expired)"})),
        )
            .into_response(),
    }
}

/// The page's data source: session summary + the live viewer URL when a
/// real tree is running (M2-06 seam). No page render -> no view_count bump.
async fn share_capability_session(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(share_token): AxumPath<String>,
) -> ApiResult {
    let row = storage::ShareStore::get_by_token(&state.db, &share_token)
        .map_err(err)?
        .ok_or_else(|| not_found("share link"))?;
    if !row.effectively_active(chrono::Utc::now()) {
        return Err(not_found("share link"));
    }
    let s = SessionStore::get(&state.db, row.session_id)
        .map_err(err)?
        .ok_or_else(|| not_found("session"))?;
    let viewer_url = state
        .browser_rt
        .live
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&row.session_id)
        .and_then(|lb| lb.live_url.clone());
    ok(json!({
        "sessionId": s.id.to_string(),
        "status": v4_session_status(&s),
        "title": s.title,
        "task": s.task,
        "viewerUrl": viewer_url,
        "viewCount": row.view_count,
    }))
}

fn v4_session_status(s: &storage::SessionRow) -> String {
    // Same mapping the v4 session views already use (SDK-verified).
    s.status.to_string()
}

/// Self-contained share page (ADR-028): fetches `./session` and embeds
/// the live viewer when the session owns a real browser tree.
fn share_page_html(token: &str) -> String {
    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Shared session — {token}</title>
<style>
  body {{ margin: 0; background: #101014; color: #e8e8ee;
         font: 16px/1.5 system-ui, sans-serif; min-height: 100vh; }}
  main {{ max-width: 960px; margin: 0 auto; padding: 24px 16px; }}
  h1 {{ font-size: clamp(1.2rem, 3vw, 1.8rem); margin: 0 0 4px; }}
  .meta {{ color: #9a9aa8; font-size: clamp(0.8rem, 2vw, 0.9rem); margin-bottom: 16px; }}
  iframe {{ width: 100%%; height: min(70vh, 720px); border: 1px solid #2a2a34;
            border-radius: 8px; background: #000; }}
  .none {{ color: #9a9aa8; font-style: italic; }}
</style>
</head>
<body>
<main>
<h1>Shared session</h1>
<div class="meta" id="meta">loading…</div>
<div id="viewer"></div>
</main>
<script>
fetch('./session').then(r => {{ if (!r.ok) throw new Error('unavailable'); return r.json(); }})
.then(s => {{
  document.getElementById('meta').textContent =
    'session ' + s.sessionId + ' — status: ' + s.status +
    (s.title ? ' — ' + s.title : '') + ' — views: ' + s.viewCount;
  const viewer = document.getElementById('viewer');
  if (s.viewerUrl) {{
    const f = document.createElement('iframe');
    f.src = s.viewerUrl;
    f.title = 'live browser view';
    viewer.appendChild(f);
  }} else {{
    viewer.innerHTML = '<p class="none">No live browser is running for this session.</p>';
  }}
}})
.catch(() => {{
  document.getElementById('meta').textContent = 'This share link is no longer available.';
}});
</script>
</body>
</html>
"#,
        token = token
    )
}

// ------------------------------------------------------------- (continued in v4b.rs)

/// Re-exported for the v4b half of the facade.
pub use crate::v4b::{
    check_proxy_provider_health, create_browser_session, create_network_policy, create_profile,
    create_proxy_provider, create_workspace, delete_extension, delete_network_policy,
    delete_profile, delete_proxy_provider, delete_workspace, delete_workspace_file,
    disconnect_integration, download_workspace_file, get_browser_proxy, get_browser_session,
    get_extension, get_network_policy, get_profile, get_workspace, get_workspace_size,
    integration_status, list_browser_downloads, list_browser_sessions, list_extensions,
    list_integration_categories, list_integrations, list_network_policies, list_profiles,
    list_proxy_providers, list_workspace_files, stripe_link_status, submit_feedback,
    update_browser_proxy, update_browser_session, update_extension, update_network_policy,
    update_profile, update_proxy_provider, update_workspace, upload_extension,
    upload_workspace_files,
};
