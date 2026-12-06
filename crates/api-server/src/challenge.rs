//! Challenge/CAPTCHA detection surface (M2-08, ADR-029) — local-only v1
//! routes over the durable challenge reports: detect (walk the live
//! tree's pages via CDP), get the current state, request a HUMAN
//! handoff, resolve it, and dispatch to an optional external solver
//! adapter (absent adapter = honest 409; the facade never pretends).

use std::sync::Arc;

use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::response::Json;
use axum::routing::{get, post};
use axum::Router;
use serde_json::{json, Value};
use storage::SessionStore;

use crate::queries::ControlPlaneState;

pub fn router() -> Router<Arc<ControlPlaneState>> {
    Router::new()
        .route(
            "/api/v1/sessions/{session_id}/challenge/detect",
            post(detect),
        )
        .route(
            "/api/v1/sessions/{session_id}/challenge",
            get(current).delete(resolve),
        )
        .route(
            "/api/v1/sessions/{session_id}/challenge/handoff",
            post(handoff),
        )
        .route("/api/v1/sessions/{session_id}/challenge/solve", post(solve))
}

fn err(status: StatusCode, detail: &str) -> (StatusCode, Json<Value>) {
    (status, Json(json!({ "detail": detail })))
}

fn parse_id(s: &str) -> Result<core_domain::LbapId, (StatusCode, Json<Value>)> {
    core_domain::LbapId::parse(s).map_err(|_| err(StatusCode::BAD_REQUEST, "invalid id"))
}

fn report_view(row: &storage::ChallengeRow) -> Value {
    let mut v = json!({
        "id": row.id.to_string(),
        "sessionId": row.session_id.to_string(),
        "kind": row.kind,
        "signals": row.signals,
        "handoffRequested": row.handoff_requested,
        "solverDispatched": row.solver_dispatched,
        "detectedAt": row.detected_at,
    });
    if let Some(url) = &row.page_url {
        v["pageUrl"] = json!(url);
    }
    if let Some(title) = &row.page_title {
        v["pageTitle"] = json!(title);
    }
    if let Some(at) = &row.resolved_at {
        v["resolvedAt"] = json!(at);
    }
    v
}

fn ok(value: Value) -> Json<Value> {
    Json(value)
}

/// Walk every page of the session's live browser tree, classify, and
/// persist a report. Honest failures: 404 unknown session, 409 no live
/// tree (detection is a REAL capability, not a guess).
async fn detect(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session_id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let id = parse_id(&session_id)?;
    SessionStore::get(&state.db, id)
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))?
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "session not found"))?;
    let cdp_port = state
        .browser_rt
        .live
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&id)
        .and_then(|lb| lb.cdp_port);
    let Some(port) = cdp_port else {
        return Err(err(
            StatusCode::CONFLICT,
            "no live browser tree for this session — nothing to inspect",
        ));
    };
    let pages = browser_runtime::cdp::challenge::detect_live(port)
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))?;
    // Session-level verdict: the WORST page wins (bot_wall beats widget
    // beats none) — a challenge anywhere in the tree blocks the session.
    let worst = pages
        .iter()
        .max_by_key(|p| match p.kind {
            browser_runtime::cdp::challenge::ChallengeKind::None => 0,
            browser_runtime::cdp::challenge::ChallengeKind::Widget => 1,
            browser_runtime::cdp::challenge::ChallengeKind::BotWall => 2,
        })
        .cloned()
        .unwrap_or(browser_runtime::cdp::challenge::PageChallenge {
            page_url: String::new(),
            page_title: String::new(),
            signals: Vec::new(),
            kind: browser_runtime::cdp::challenge::ChallengeKind::None,
        });
    let row = storage::ChallengeStore::record(
        &state.db,
        id,
        worst.kind.as_str(),
        &worst.signals,
        if worst.page_url.is_empty() {
            None
        } else {
            Some(&worst.page_url)
        },
        if worst.page_title.is_empty() {
            None
        } else {
            Some(&worst.page_title)
        },
    )
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))?;
    let mut view = report_view(&row);
    view["pagesInspected"] = json!(pages.len());
    Ok(ok(view))
}

/// The session's current challenge state (latest report) or honest null.
async fn current(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session_id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let id = parse_id(&session_id)?;
    match storage::ChallengeStore::latest(&state.db, id)
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))?
    {
        None => Ok(ok(Value::Null)),
        Some(row) => Ok(ok(report_view(&row))),
    }
}

/// Route to a HUMAN: flag the latest report. The flag is durable so an
/// operator polling the surface sees the request even after restarts.
async fn handoff(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session_id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let id = parse_id(&session_id)?;
    if storage::ChallengeStore::latest(&state.db, id)
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))?
        .is_none()
    {
        return Err(err(
            StatusCode::NOT_FOUND,
            "no challenge report — run detect first",
        ));
    }
    let row = storage::ChallengeStore::set_handoff(&state.db, id, true)
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))?;
    Ok(ok(report_view(&row)))
}

/// The human handled it: stamp resolved_at on the latest report.
async fn resolve(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session_id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let id = parse_id(&session_id)?;
    let row = storage::ChallengeStore::resolve(&state.db, id)
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))?;
    Ok(ok(report_view(&row)))
}

/// Dispatch the latest report to the configured external solver adapter
/// (env `LBAP_CAPTCHA_SOLVER_URL`). No adapter = honest 409; adapter
/// failure = honest 502. The facade never fakes a solve.
async fn solve(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session_id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let id = parse_id(&session_id)?;
    let row = storage::ChallengeStore::latest(&state.db, id)
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))?
        .ok_or_else(|| {
            err(
                StatusCode::NOT_FOUND,
                "no challenge report — run detect first",
            )
        })?;
    let Some(solver_url) = state.config.captcha_solver_url.clone() else {
        return Err(err(
            StatusCode::CONFLICT,
            "no external solver adapter configured (LBAP_CAPTCHA_SOLVER_URL is unset)",
        ));
    };
    let payload = json!({
        "sessionId": row.session_id.to_string(),
        "kind": row.kind,
        "signals": row.signals,
        "pageUrl": row.page_url,
        "detectedAt": row.detected_at,
    });
    // Blocking HTTP in a worker thread; a stuck adapter must not wedge
    // the control plane (10s budget).
    let dispatch = tokio::task::spawn_blocking(move || {
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .map_err(|e| e.to_string())?;
        client
            .post(&solver_url)
            .json(&payload)
            .send()
            .and_then(|r| r.error_for_status())
            .map(|r| r.text().unwrap_or_default())
            .map_err(|e| e.to_string())
    })
    .await;
    match dispatch {
        Ok(Ok(_body)) => {
            let row = storage::ChallengeStore::set_solver_dispatched(&state.db, id, true)
                .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))?;
            Ok(ok(json!({
                "dispatched": true,
                "report": report_view(&row),
            })))
        }
        Ok(Err(adapter_err)) => Err(err(
            StatusCode::BAD_GATEWAY,
            &format!("solver adapter rejected the dispatch: {adapter_err}"),
        )),
        Err(join_err) => Err(err(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("solver dispatch task failed: {join_err}"),
        )),
    }
}

// Re-exported for convenience in tests that assert on the taxonomy.
pub use browser_runtime::cdp::challenge::ChallengeKind;

/// Delete-side seam is wired in v4.rs cascade_delete_session (ZDR).
pub fn cascade_purge(state: &Arc<ControlPlaneState>, id: core_domain::LbapId) {
    let _ = storage::ChallengeStore::delete_for_session(&state.db, id);
}
