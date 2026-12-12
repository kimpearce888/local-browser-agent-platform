//! LBAP v5.0 API server library: loopback-only router (web control
//! plane law) — base routes, read-model queries (M1-10), Live Viewer WS
//! bridge (M1-09) and the M1-11 attach pump. The binary (`main.rs`) is
//! a thin loopback listener; the acceptance gate drives this library. The Live Viewer
//! WS bridge (`viewer.rs`, M1-09) is tested and ready; the full `/api/v1`
//! surface and the Cloud V4 `/api/v4` facade (verified against the vendored
//! OpenAPI) are implemented in M1/M2 on this same router, and the viewer
//! route is mounted into production at the M1-11 setup/attach wiring.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Json;
use axum::routing::get;
use axum::Router;
use serde_json::json;

pub mod approvals;
pub mod attach;
pub mod auth;
pub mod canary_boot;
pub mod challenge;
pub mod integrations_oauth;
pub mod providers;
pub mod queries;
pub mod recordings;
pub mod runner;
pub mod runtime;
pub mod schedules;
pub mod secrets;
pub mod skills;
pub mod static_files;
pub mod teams;
pub mod v4;
pub mod v4b;
pub mod viewer;
pub mod webhooks;
pub mod workflows;
pub mod zdr;

/// Immutable build/runtime facts served by `/api/v1/meta`.
#[derive(Debug, Clone)]
pub struct ServerMeta {
    pub name: &'static str,
    pub version: &'static str,
    pub spec: &'static str,
    pub milestone: &'static str,
}

impl ServerMeta {
    #[must_use]
    pub const fn current() -> Self {
        Self {
            name: "local-browser-agent-platform",
            version: env!("CARGO_PKG_VERSION"),
            spec: "5.0",
            milestone: "v1.0",
        }
    }
}

/// Build the API router. Kept as a function so tests can drive it without a
/// real listener.
pub fn build_router(meta: ServerMeta) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route(
            "/api/v1/meta",
            get(move |state: State<ServerMeta>| {
                let meta = state.0.clone();
                async move { meta_response(&meta) }
            }),
        )
        .with_state(meta)
}

async fn healthz() -> impl IntoResponse {
    Json(json!({"status": "ok"}))
}

fn meta_response(meta: &ServerMeta) -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::OK,
        Json(json!({
            "name": meta.name,
            "version": meta.version,
            "spec": meta.spec,
            "milestone": meta.milestone,
            "cloud_fallback": false,
        })),
    )
}

/// Bind loopback-only and serve until shutdown, with the full control
/// plane mounted: read-model queries (M1-10) over a storage Db at
/// `<default_store_root>/control_plane.sqlite` plus the Live Viewer WS
/// bridge (M1-09; gateway attach lands with M1-11's setup flow).
pub async fn serve(addr: SocketAddr) -> Result<SocketAddr, std::io::Error> {
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .finish();
    let _ = tracing::subscriber::set_global_default(subscriber);
    // ADR-035: canary redaction at boot — BEFORE any persistence path
    // can accept a payload. Absence is loud (eprintln), never silent.
    if let Some(line) = canary_boot::install_canary_redaction() {
        tracing::info!("{line}");
    }
    let app = match control_plane_router() {
        Ok(app) => app,
        Err(e) => {
            eprintln!("control plane unavailable: {e}");
            build_router(ServerMeta::current())
        }
    };
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let bound = listener.local_addr()?;
    tracing::info!("LBAP API server listening on {bound} (loopback-only)");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await?;
    Ok(bound)
}

/// Bind and serve in the BACKGROUND, returning the bound address
/// immediately (integration-test seam: the caller keeps its runtime
/// alive while exercising the real HTTP surface). Same control-plane
/// router as `serve`, minus the tracing init.
pub async fn spawn_serve(addr: SocketAddr) -> Result<SocketAddr, std::io::Error> {
    spawn_serve_with(addr, queries::ControlPlaneConfig::from_env().data_root).await
}

/// `spawn_serve` with an explicit data root — the integration-test seam
/// that avoids env races. (M13-02 D23: the unused `_auth_required`
/// parameter is gone; the gate follows `LBAP_API_KEY`/persisted kv
/// exactly like every other entry point.)
pub async fn spawn_serve_with(
    addr: SocketAddr,
    data_root: std::path::PathBuf,
) -> Result<SocketAddr, std::io::Error> {
    spawn_serve_with_handle(addr, data_root)
        .await
        .map(|(bound, _handle)| bound)
}

/// A handle into the RUNNING control plane. The desktop shell keeps one
/// so Quit can tear the child process trees down explicitly instead of
/// hoping the OS reaps them (M13-02 D22).
#[derive(Clone)]
pub struct ControlPlaneHandle {
    state: Arc<queries::ControlPlaneState>,
}

impl ControlPlaneHandle {
    /// Reap EVERY live browser tree (SIGTERM→SIGKILL escalation,
    /// `taskkill /F /T` on Windows) and kill every tracked Python
    /// worker child. Returns the number of browser trees stopped.
    pub async fn shutdown(&self) -> usize {
        let ids: Vec<core_domain::LbapId> = self
            .state
            .browser_rt
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keys()
            .cloned()
            .collect();
        let mut stopped = 0;
        for id in ids {
            if crate::v4b::stop_live_tree(&self.state, id).await.is_some() {
                stopped += 1;
            }
        }
        if let Some(worker) = self.state.browser_rt.worker() {
            let _killed = worker.kill_all_children();
        }
        stopped
    }
}

/// `spawn_serve_with` also returning the control-plane handle — the
/// embedder (desktop shell) owns explicit child-tree teardown on quit.
pub async fn spawn_serve_with_handle(
    addr: SocketAddr,
    data_root: std::path::PathBuf,
) -> Result<(SocketAddr, ControlPlaneHandle), std::io::Error> {
    let (app, state) = control_plane_parts(data_root).map_err(std::io::Error::other)?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let bound = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await;
    });
    Ok((bound, ControlPlaneHandle { state }))
}

/// Open the control-plane Db, apply migrations, resolve config from env,
/// and build the full router (queries + viewer bridge). API-key auth
/// follows `LBAP_API_KEY` (default OFF — local-first).
fn control_plane_router() -> Result<Router, String> {
    control_plane_router_in(queries::ControlPlaneConfig::from_env().data_root)
}

/// Explicit-argument variant (ADR-047 §4): tests and embedders build
/// the router WITHOUT env races, on a chosen data root.
pub fn control_plane_router_in(data_root: std::path::PathBuf) -> Result<Router, String> {
    control_plane_parts(data_root).map(|(router, _state)| router)
}

/// The full control-plane builder returning the shared state handle too
/// (the shutdown seam the desktop shell needs — M13-02 D22).
fn control_plane_parts(
    data_root: std::path::PathBuf,
) -> Result<(Router, Arc<queries::ControlPlaneState>), String> {
    std::fs::create_dir_all(&data_root)
        .map_err(|e| format!("data root {}: {e}", data_root.display()))?;
    let db =
        storage::Db::open(&data_root.join("control_plane.sqlite")).map_err(|e| e.to_string())?;
    storage::migrations::apply(&db).map_err(|e| e.to_string())?;
    let mut config = queries::ControlPlaneConfig::from_env();
    // ADR-047 §4 contract honored for REAL: the explicit data_root is
    // not just the sqlite location — the whole config runs on it (the
    // worker-runs dirs, the artifact store). from_env's XDG default
    // would leak worker logs + artifacts outside the chosen root.
    config.data_root = data_root.clone();
    let db = Arc::new(db);
    // ADR-026: browser sessions marked `launched` whose process tree died
    // with the previous server are reconciled to the terminal state before
    // the API serves — `active` after a restart would be a lie.
    let reconciled = crate::v4b::reconcile_orphaned_browsers(&db);
    if reconciled > 0 {
        eprintln!("lbap: reconciled {reconciled} orphaned browser session(s) at boot");
    }
    let browser_rt = crate::v4b::BrowserRuntimeState::from_config(&config);
    // M7-01 (ADR-057): install the REAL worker runtime when the host can
    // run workers (uv + worker checkout + Chromium); Unavailable keeps
    // reporting honestly otherwise. State is assembled before Arc::new
    // so the runner swap needs no interior mutability.
    let worker_runtime = crate::runner::HostWorkerRuntime::from_config(
        Arc::clone(&db),
        &config,
        browser_rt.executable.is_some(),
    );
    // M11-02: the local API key — env wins, then the persisted kv. A
    // key present at boot turns the gate ON (see auth::authorize).
    let boot_key = std::env::var("LBAP_API_KEY")
        .ok()
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty())
        .or_else(|| {
            storage::LocalConfig::get(&db, crate::providers::LOCAL_API_KEY_CONFIG)
                .ok()
                .flatten()
        });
    let api_key_handle = Arc::new(std::sync::RwLock::new(boot_key));
    let real_step = worker_runtime.as_ref().map(|w| {
        Arc::new(crate::runner::RealStepRunner {
            runtime: Arc::clone(w),
            state: std::sync::OnceLock::new(),
        })
    });
    let real_task = worker_runtime.as_ref().map(|w| {
        Arc::new(crate::runner::RealTaskRunner {
            runtime: Arc::clone(w),
            state: std::sync::OnceLock::new(),
        })
    });
    let step_runner: Arc<dyn workflow_engine::StepRunner + Send + Sync> = match &real_step {
        Some(r) => Arc::clone(r) as Arc<dyn workflow_engine::StepRunner + Send + Sync>,
        None => Arc::new(workflow_engine::UnavailableRunner {
            reason: "host worker runtime not available in this process".to_string(),
        }),
    };
    let task_runner: Arc<dyn ::teams::TaskRunner + Send + Sync> = match &real_task {
        Some(r) => Arc::clone(r) as Arc<dyn ::teams::TaskRunner + Send + Sync>,
        None => Arc::new(::teams::UnavailableTaskRunner {
            reason: "host worker runtime not available in this process".to_string(),
        }),
    };
    let state = Arc::new(queries::ControlPlaneState {
        auth: crate::auth::AuthConfig::from_env(),
        api_key: api_key_handle,
        db,
        config,
        meta: ServerMeta::current(),
        browser_rt,
        secrets: Default::default(),
        // M3-07 (ADR-040): honest defaults — the runners report WHY
        // they cannot run (no host worker in this process) instead of
        // pretending; per-step on_failure semantics still exercise.
        step_runner: Some(step_runner),
        task_runner: Some(task_runner),
        slot_scheduler: Default::default(),
    });
    // Attach the state handle the sync runners need for drives, then
    // install the worker into browser_rt (OnceLock) for create_run.
    if let Some(r) = &real_step {
        r.attach_state(Arc::clone(&state));
    }
    if let Some(r) = &real_task {
        r.attach_state(Arc::clone(&state));
    }
    if worker_runtime.is_some() {
        crate::runner::HostWorkerRuntime::install(&state);
    }
    // M7-06 (ADR-061): the webhook retry pump — due deliveries are
    // re-POSTed with exponential backoff until delivered or DLQ'd.
    crate::webhooks::spawn_retry_pump(Arc::clone(&state));
    // M7-06: run-terminal events from the worker runtime fan out to the
    // signed webhook pipeline.
    {
        let hook_state = Arc::clone(&state);
        agent_runtime::set_event_hook(std::sync::Arc::new(move |event, data| {
            crate::webhooks::emit_event(&hook_state, event, data);
        }));
    }
    // M7-02b (ADR-058): the HAR capture gate resolves ONCE at serve
    // setup (LBAP_HAR_CAPTURE=1); unset keeps every existing
    // deployment and hermetic test at zero-capture behavior.
    let _ = state.browser_rt.har_enabled.set(
        std::env::var("LBAP_HAR_CAPTURE")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false),
    );
    // M7-03 (ADR-059): recording gate resolves ONCE at serve setup
    // (LBAP_RECORDING=1; default OFF).
    let _ = state.browser_rt.recording_enabled.set(
        std::env::var("LBAP_RECORDING")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false),
    );
    // ADR-027: browser session timeout reaper — the background loop reaps
    // every live tree past config.browser_session_timeout_secs. Spawned
    // only when a runtime already exists (serve context); tests drive
    // reap_expired_browsers directly.
    if tokio::runtime::Handle::try_current().is_ok() {
        let reaper_state = Arc::clone(&state);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(15)).await;
                let _ = crate::v4b::reap_expired_browsers(&reaper_state).await;
            }
        });
    }
    // M10-04: the background scheduler ticker — due cron/interval
    // schedules fire WITHOUT an external POST /api/v4/scheduler/tick
    // sidecar (30s pass; cron granularity is a minute, so a due fire
    // waits at most one pass). Each pass generates its own run-scoped
    // audit id; a failed pass is logged honestly and the loop continues.
    if tokio::runtime::Handle::try_current().is_ok() {
        let ticker_state = Arc::clone(&state);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                let now = chrono::Utc::now();
                let run_id = core_domain::LbapId::generate();
                match crate::schedules::tick_once(&ticker_state, now, run_id).await {
                    Ok((fired, skipped)) if !fired.is_empty() || !skipped.is_empty() => {
                        eprintln!(
                            "lbap: scheduler tick fired {} schedule(s), skipped {}",
                            fired.len(),
                            skipped.len()
                        );
                    }
                    Ok(_) => {}
                    Err((status, body)) => {
                        eprintln!("lbap: scheduler tick failed ({}): {}", status, body.0);
                    }
                }
            }
        });
    }
    // Detached viewer: honest errors until a browser attaches (M1-11
    // attach wiring runs when a session launches).
    let viewer = attach::detached_viewer_state(browser_runtime::input_dispatch::Viewport {
        width: 1280,
        height: 720,
    });
    // M7-08 (ADR-063): the built UI is served at / with SPA fallback —
    // unmatched paths fall through to the dist assets (honest 404 JSON
    // when no dist is built).
    let router = queries::build_router(Arc::clone(&state), viewer)
        .fallback(crate::static_files::spa_fallback);
    Ok((router, state))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    #[tokio::test]
    async fn healthz_is_ok() {
        let app = build_router(ServerMeta::current());
        let res = app
            .oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["status"], "ok");
    }

    #[tokio::test]
    async fn meta_reports_no_cloud_fallback() {
        let app = build_router(ServerMeta::current());
        let res = app
            .oneshot(
                Request::get("/api/v1/meta")
                    .header("host", "127.0.0.1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["name"], "local-browser-agent-platform");
        assert_eq!(v["spec"], "5.0");
        assert_eq!(v["milestone"], "v1.0");
        assert_eq!(v["cloud_fallback"], false);
    }

    #[tokio::test]
    async fn unknown_routes_are_404() {
        let app = build_router(ServerMeta::current());
        let res = app
            .oneshot(Request::get("/api/v1/nope").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }
}
