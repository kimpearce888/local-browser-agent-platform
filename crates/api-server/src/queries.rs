//! `/api/v1` read-model for the Local Web Control Plane (PSD §3.3,
//! M1-10, ADR-020): every route is GET-only and backed by real state —
//! storage tables, agent-runtime discovery/contract constants, and
//! browser-runtime executable resolution. Mutations are M1-11's
//! acceptance-flow work; the UI renders mutation affordances disabled
//! with an "M1-11" label instead of pretending.
//!
//! Hermeticity: nothing here reads global env directly — handlers use
//! the injected `ControlPlaneConfig` (resolved in `main()`, overridden
//! in tests), matching the `LaunchOptions` pattern.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path as AxumPath, Query as AxumQuery, State};
use axum::response::IntoResponse;
use axum::response::Json;
use axum::routing::get;
use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use agent_runtime::clamp;
use agent_runtime::discovery;
use agent_runtime::ProviderKind;
use browser_runtime::chromium;
use core_domain::LbapId;
use storage::{Db, EventStore, ProfileStore, RunStore};

/// One setup/diagnostics check outcome.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub struct Check {
    pub id: String,
    pub label: String,
    /// ok | warn | fail
    pub status: String,
    pub detail: String,
    /// Required checks block the Setup Wizard's completion.
    pub required: bool,
}

/// Resolved control-plane configuration (env defaults, injected in tests).
#[derive(Debug, Clone)]
pub struct ControlPlaneConfig {
    pub data_root: PathBuf,
    pub browsers_cache_root: PathBuf,
    pub chromium_path: Option<PathBuf>,
    pub worker_dir: Option<PathBuf>,
    /// Resolved `uv` binary (worker setup path). Injected, never read
    /// from PATH inside handlers — CI runners legitimately lack it.
    pub uv: Option<PathBuf>,
    pub lm_studio_url: String,
    pub ollama_url: String,
    /// ADR-027: a browser session tree older than this is reaped by the
    /// background loop (timeoutAt is reported as started + this value).
    pub browser_session_timeout_secs: u64,
    /// ADR-028: share-link TTL window in seconds (0 = never expires).
    pub share_ttl_secs: u64,
    /// ADR-029: external CAPTCHA solver adapter URL (None = solve is an
    /// honest 409 — no adapter configured).
    pub captcha_solver_url: Option<String>,
    /// ADR-033: Split Sandbox mode (PSD §3.4). Default Restricted:
    /// Chromium keeps its native sandbox (root launch refused honestly);
    /// `trusted-host` is an explicit operator opt-in.
    pub sandbox_mode: policy_security::SandboxMode,
    /// ADR-034: Split-Plane Egress Gateway. When true, every browser
    /// create spawns a per-session loopback proxy (telemetry deny +
    /// private/metadata block + narrow inference bridge) and launches
    /// Chromium with `--proxy-server` pointing at it. Default OFF until
    /// per-session policies surface in the API (M3-05/M3-08).
    pub egress_proxy_enabled: bool,
}

impl ControlPlaneConfig {
    /// Env-driven resolution (PSD §4 layout): `LBAP_DATA_DIR` →
    /// storage's default store root; `LBAP_BROWSERS_DIR` →
    /// chromium cache root; `LBAP_CHROMIUM_PATH` → executable;
    /// `LBAP_WORKER_DIR` → host worker checkout; provider URLs default
    /// to loopback LM Studio / Ollama.
    #[must_use]
    pub fn from_env() -> Self {
        Self {
            data_root: storage::artifacts::default_store_root(),
            browsers_cache_root: chromium::default_browsers_cache_root(),
            chromium_path: std::env::var("LBAP_CHROMIUM_PATH")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from),
            worker_dir: std::env::var("LBAP_WORKER_DIR")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::current_dir()
                        .ok()
                        .map(|cwd| cwd.join("python/host_worker"))
                }),
            uv: which("uv"),
            lm_studio_url: std::env::var("LBAP_LMSTUDIO_URL")
                .unwrap_or_else(|_| "http://127.0.0.1:1234".to_string()),
            ollama_url: std::env::var("LBAP_OLLAMA_URL")
                .unwrap_or_else(|_| "http://127.0.0.1:11434".to_string()),
            browser_session_timeout_secs: std::env::var("LBAP_BROWSER_SESSION_TIMEOUT_SECS")
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .unwrap_or(3_600),
            share_ttl_secs: std::env::var("LBAP_SHARE_TTL_SECS")
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .unwrap_or(86_400),
            captcha_solver_url: std::env::var("LBAP_CAPTCHA_SOLVER_URL")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            sandbox_mode: match std::env::var("LBAP_SANDBOX_MODE") {
                Ok(raw) => policy_security::SandboxMode::parse(&raw).unwrap_or_else(|e| {
                    // Unknown values must NOT silently pick a mode.
                    eprintln!("split-sandbox config error: {e}");
                    policy_security::SandboxMode::default()
                }),
                Err(_) => policy_security::SandboxMode::default(),
            },
            egress_proxy_enabled: std::env::var("LBAP_EGRESS_PROXY")
                .map(|v| {
                    let v = v.trim().to_ascii_lowercase();
                    v == "1" || v == "true" || v == "on" || v == "yes"
                })
                .unwrap_or(false),
        }
    }
}

/// Shared control-plane state (one per server).
pub struct ControlPlaneState {
    /// The step runner wired into workflow executions (M3-07,
    /// ADR-040). None = no host runner configured; the execute-steps
    /// path refuses honestly instead of pretending to run.
    pub step_runner: Option<std::sync::Arc<dyn workflow_engine::StepRunner + Send + Sync>>,
    /// The team task runner (M3-07): executes team task turns and
    /// reports ledger artifacts.
    pub task_runner: Option<std::sync::Arc<dyn teams::TaskRunner + Send + Sync>>,
    /// Lazily-initialized GPU/VRAM slot scheduler, shared across
    /// ticks. Arc<OnceLock<_>> so every constructor site can default it.
    /// Lazily-initialized GPU/VRAM slot scheduler, shared across
    /// ticks. Arc<OnceLock<_>> so every constructor site can default it.
    pub slot_scheduler: std::sync::Arc<
        std::sync::OnceLock<std::sync::Arc<agent_runtime::slot_scheduler::SlotScheduler>>,
    >,
    pub db: Arc<Db>,
    pub config: ControlPlaneConfig,
    pub meta: crate::ServerMeta,
    /// M2-05 (ADR-026): real chromium supervision for /api/v4/browsers.
    pub browser_rt: crate::v4b::BrowserRuntimeState,
    /// M3-03b (ADR-036): lazily-opened secrets vault handle.
    pub secrets: crate::secrets::SecretsHandle,
    /// M11-01: lean single-user API-key auth (see auth.rs) — OFF
    /// unless `LBAP_API_KEY` is configured (local-first default).
    pub auth: crate::auth::AuthConfig,
    /// M11-02: the LIVE local API key behind the gate — RwLock because
    /// POST /api/v1/local-api-key/rotate swaps it without a restart.
    /// `Some(k)` = the gate is ON (see auth::authorize).
    pub api_key: Arc<std::sync::RwLock<Option<String>>>,
}

/// Build the full read-model router and merge it over the base router,
/// plus the Live Viewer WS route bound to `viewer` (M1-11 attach wiring).
pub fn build_router(
    state: Arc<ControlPlaneState>,
    viewer: Arc<crate::viewer::ViewerState>,
) -> Router {
    let queries: Router<Arc<ControlPlaneState>> = Router::new()
        .route("/api/v1/diagnostics", get(diagnostics))
        .route("/api/v1/browsers", get(browsers))
        .route("/api/v1/profiles", get(profiles))
        .route("/api/v1/sessions", get(sessions))
        .route("/api/v1/runs", get(runs_list))
        .route("/api/v1/runs/{id}", get(run_detail))
        .route("/api/v1/runs/{id}/events", get(run_events))
        .route("/api/v1/models", get(models))
        .route("/api/v1/agents", get(agents))
        // M2-06 (ADR-027): per-session live viewer — an HTML page that
        // plays the session's screencast, and the WS it consumes. Paths
        // are distinct from the M1-11 detached trunk route
        // (/api/v1/viewer/{session}) so both coexist.
        .route(
            "/api/v1/viewer/{session}/live",
            get(crate::v4b::viewer_live_page),
        )
        .route(
            "/api/v1/viewer/{session}/stream",
            get(crate::v4b::viewer_session_ws),
        );
    // viewer::build_router already carries the base routes (/healthz,
    // /api/v1/meta), so IT is the trunk; queries merge onto it.
    crate::viewer::build_router(viewer, state.meta.clone())
        .merge(queries.with_state(state.clone()))
        .merge(crate::v4::router().with_state(state.clone()))
        .merge(crate::challenge::router().with_state(state.clone()))
        .merge(crate::skills::router().with_state(state.clone()))
        .merge(crate::secrets::router().with_state(state.clone()))
        .merge(crate::approvals::router().with_state(state.clone()))
        .merge(crate::zdr::router().with_state(state.clone()))
        .merge(crate::workflows::router().with_state(state.clone()))
        .merge(crate::schedules::router().with_state(state.clone()))
        .merge(crate::recordings::router().with_state(state.clone()))
        .merge(crate::teams::router().with_state(state.clone()))
        // ONE middleware over EVERYTHING (M11-01): the lean single-user
        // API-key gate — OFF unless `LBAP_API_KEY` is configured; when
        // ON, /api/v4 always requires the key and other routes only
        // from non-loopback peers. The layer applies to all routes
        // merged above it.
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::auth::authorize,
        ))
}

// ------------------------------------------------------------- diagnostics

async fn diagnostics(State(state): State<Arc<ControlPlaneState>>) -> impl IntoResponse {
    Json(diagnostics_payload(&state).await)
}

/// Compute the diagnostics document. Public for tests.
pub async fn diagnostics_payload(state: &ControlPlaneState) -> Value {
    let mut checks: Vec<Check> = Vec::new();
    checks.push(Check {
        id: "meta".to_string(),
        label: "Platform build".to_string(),
        status: "ok".to_string(),
        detail: format!(
            "LBAP v{} (spec {}, milestone {})",
            state.meta.version, state.meta.spec, state.meta.milestone
        ),
        required: true,
    });
    checks.push(check_data_dir(&state.config));
    checks.push(check_browser_cache(&state.config));
    checks.push(check_chromium(&state.config));
    checks.push(check_worker(&state.config));
    checks.push(probe_provider("lm_studio", "LM Studio", &state.config.lm_studio_url).await);
    checks.push(probe_provider("ollama", "Ollama", &state.config.ollama_url).await);
    // Ready = every REQUIRED check is fully ok. A required check that is
    // only warn (e.g. chromium not yet installed) blocks the wizard —
    // that is exactly what the setup flow exists to resolve.
    let ready = checks.iter().all(|c| !c.required || c.status == "ok");
    json!({
        "checks": checks,
        "ready": ready,
    })
}

fn check_data_dir(config: &ControlPlaneConfig) -> Check {
    let probe = config.data_root.join(".lbap-write-probe");
    match std::fs::write(&probe, b"probe") {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            Check {
                id: "data_dir".to_string(),
                label: "Data directory writable".to_string(),
                status: "ok".to_string(),
                detail: config.data_root.display().to_string(),
                required: true,
            }
        }
        Err(e) => Check {
            id: "data_dir".to_string(),
            label: "Data directory writable".to_string(),
            status: "fail".to_string(),
            detail: format!("{}: {e}", config.data_root.display()),
            required: true,
        },
    }
}

fn check_browser_cache(config: &ControlPlaneConfig) -> Check {
    let exists = config.browsers_cache_root.exists();
    Check {
        id: "browsers_cache".to_string(),
        label: "Browser cache root".to_string(),
        status: if exists { "ok" } else { "warn" }.to_string(),
        detail: format!(
            "{} ({})",
            config.browsers_cache_root.display(),
            if exists {
                "present"
            } else {
                "created on first install"
            }
        ),
        required: false,
    }
}

fn check_chromium(config: &ControlPlaneConfig) -> Check {
    // allow_download=false: a GET never downloads; the report is honest.
    let resolved = match &config.chromium_path {
        Some(p) => Ok(p.clone()),
        None => chromium::resolve_executable(false),
    };
    match resolved {
        Ok(path) => Check {
            id: "chromium".to_string(),
            label: "Chromium executable".to_string(),
            status: if path.exists() { "ok" } else { "warn" }.to_string(),
            detail: path.display().to_string(),
            required: true,
        },
        Err(e) => Check {
            id: "chromium".to_string(),
            label: "Chromium executable".to_string(),
            status: "warn".to_string(),
            detail: format!("not found (setup can install: {e})"),
            required: true,
        },
    }
}

fn check_worker(config: &ControlPlaneConfig) -> Check {
    match &config.worker_dir {
        Some(dir) => {
            let worker_py = dir.join("worker.py");
            let uv = config.uv.as_ref();
            let status = if worker_py.exists() && uv.is_some() {
                "ok"
            } else if worker_py.exists() {
                "warn"
            } else {
                "fail"
            };
            Check {
                id: "worker".to_string(),
                label: "Host worker (Python)".to_string(),
                status: status.to_string(),
                detail: format!(
                    "worker.py {} · uv {}",
                    if worker_py.exists() {
                        "found"
                    } else {
                        "missing"
                    },
                    uv.map(|p| p.display().to_string())
                        .unwrap_or_else(|| "missing".to_string()),
                ),
                required: true,
            }
        }
        None => Check {
            id: "worker".to_string(),
            label: "Host worker (Python)".to_string(),
            status: "fail".to_string(),
            detail: "LBAP_WORKER_DIR unset and no default checkout".to_string(),
            required: true,
        },
    }
}

fn which(bin: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(bin))
        .find(|p| p.is_file())
}

async fn probe_provider(id: &str, label: &str, base_url: &str) -> Check {
    // Extract host:port and try a TCP connect — no HTTP data sent.
    let addr = provider_addr(base_url);
    match addr {
        Some(addr) => match tokio::time::timeout(
            Duration::from_millis(300),
            tokio::net::TcpStream::connect(addr),
        )
        .await
        {
            Ok(Ok(_)) => Check {
                id: id.to_string(),
                label: format!("{label} provider"),
                status: "ok".to_string(),
                detail: format!("reachable at {base_url}"),
                required: false,
            },
            Ok(Err(e)) => Check {
                id: id.to_string(),
                label: format!("{label} provider"),
                status: "warn".to_string(),
                detail: format!(
                    "not reachable at {base_url} ({e}) — start it or configure another provider"
                ),
                required: false,
            },
            Err(_) => Check {
                id: id.to_string(),
                label: format!("{label} provider"),
                status: "warn".to_string(),
                detail: format!("no response within 300ms at {base_url}"),
                required: false,
            },
        },
        None => Check {
            id: id.to_string(),
            label: format!("{label} provider"),
            status: "warn".to_string(),
            detail: format!("unparseable provider URL {base_url:?}"),
            required: false,
        },
    }
}

fn provider_addr(base_url: &str) -> Option<SocketAddr> {
    let rest = base_url
        .strip_prefix("http://")
        .or_else(|| base_url.strip_prefix("https://"))?;
    let hostport = rest.split('/').next()?;
    if hostport.starts_with("127.0.0.1") || hostport.starts_with("localhost") {
        hostport.parse().ok()
    } else {
        None
    }
}

// ---------------------------------------------------------------- browsers

async fn browsers(State(state): State<Arc<ControlPlaneState>>) -> impl IntoResponse {
    Json(browsers_payload(&state.config))
}

/// Public for tests.
pub fn browsers_payload(config: &ControlPlaneConfig) -> Value {
    let resolved = match &config.chromium_path {
        Some(p) => Ok(p.clone()),
        None => chromium::resolve_executable(false),
    };
    let (found, executable) = match resolved {
        Ok(path) if path.exists() => (true, Some(path.display().to_string())),
        Ok(path) => (false, Some(path.display().to_string())),
        Err(e) => (false, Some(format!("unresolved: {e}"))),
    };
    json!({
        "executable": executable,
        "found": found,
        "download_available": true,
        "cache_root": config.browsers_cache_root.display().to_string(),
        "defaults": {
            "headless": true,
            "remote_debugging_port": 0,
            "viewport": { "width": 1280, "height": 720 },
        },
        "note": "Launch mutations arrive with the M1-11 acceptance flow.",
    })
}

// ---------------------------------------------------------------- profiles

async fn profiles(State(state): State<Arc<ControlPlaneState>>) -> impl IntoResponse {
    match ProfileStore::list(&state.db) {
        Ok(rows) => {
            let enriched: Vec<Value> = rows
                .iter()
                .map(|p| {
                    let links =
                        ProfileStore::links_for_profile(&state.db, p.id).unwrap_or_default();
                    json!({
                        "id": p.id.to_string(),
                        "name": p.name,
                        "current_version": p.current_version,
                        "chrome_kind": p.chrome_kind,
                        "last_used_at": p.last_used_at,
                        "created_at": p.created_at,
                        "live_sessions": links.len(),
                    })
                })
                .collect();
            Json(json!({ "profiles": enriched }))
        }
        Err(e) => Json(json!({ "error": e.to_string() })),
    }
}

// ---------------------------------------------------------------- sessions

async fn sessions(State(state): State<Arc<ControlPlaneState>>) -> impl IntoResponse {
    match ProfileStore::sessions(&state.db) {
        Ok(rows) => {
            let rows: Vec<Value> = rows
                .iter()
                .map(|r| {
                    json!({
                        "session_id": r.session_id.to_string(),
                        "profile_id": r.profile_id.to_string(),
                        "snapshot_version": r.snapshot_version,
                        "used_at": r.used_at,
                    })
                })
                .collect();
            Json(json!({ "sessions": rows }))
        }
        Err(e) => Json(json!({ "error": e.to_string() })),
    }
}

// -------------------------------------------------------------------- runs

#[derive(Debug, Deserialize)]
pub struct RunsQuery {
    pub project: Option<String>,
    pub limit: Option<u32>,
}

async fn runs_list(
    State(state): State<Arc<ControlPlaneState>>,
    AxumQuery(query): AxumQuery<RunsQuery>,
) -> impl IntoResponse {
    let project = match &query.project {
        Some(raw) => match LbapId::parse(raw) {
            Ok(id) => Some(id),
            Err(e) => return Json(json!({ "error": format!("bad project id: {e}") })),
        },
        None => None,
    };
    match RunStore::list(&state.db, project.as_ref(), query.limit.unwrap_or(50)) {
        Ok(rows) => {
            let rows: Vec<Value> = rows
                .iter()
                .map(|r| {
                    json!({
                        "id": r.id.to_string(),
                        "project_id": r.project_id.to_string(),
                        "session_id": r.session_id.to_string(),
                        "run_status": r.run_status,
                        "is_done": r.is_done,
                        "is_successful": r.is_successful,
                        "judgement": r.judgement,
                        "final_result": r.final_result,
                        "created_at": r.created_at,
                        "updated_at": r.updated_at,
                    })
                })
                .collect();
            Json(json!({ "runs": rows }))
        }
        Err(e) => Json(json!({ "error": e.to_string() })),
    }
}

async fn run_detail(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(id): AxumPath<String>,
) -> impl IntoResponse {
    let run_id = match LbapId::parse(&id) {
        Ok(v) => v,
        Err(e) => return Json(json!({ "error": format!("bad run id: {e}") })),
    };
    match RunStore::get(&state.db, run_id) {
        Ok(Some(r)) => Json(json!({
            "id": r.id.to_string(),
            "project_id": r.project_id.to_string(),
            "session_id": r.session_id.to_string(),
            "run_status": r.run_status,
            "is_done": r.is_done,
            "is_successful": r.is_successful,
            "judgement": r.judgement,
            "final_result": r.final_result,
            "structured_output": r.structured_output,
            "usage": r.usage,
            "created_at": r.created_at,
            "updated_at": r.updated_at,
        })),
        Ok(None) => Json(json!({ "error": "run not found" })),
        Err(e) => Json(json!({ "error": e.to_string() })),
    }
}

async fn run_events(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(id): AxumPath<String>,
) -> impl IntoResponse {
    let run_id = match LbapId::parse(&id) {
        Ok(v) => v,
        Err(e) => return Json(json!({ "error": format!("bad run id: {e}") })),
    };
    match EventStore::list_for_run(&state.db, run_id) {
        Ok(rows) => {
            let rows: Vec<Value> = rows
                .iter()
                .map(|e| {
                    json!({
                        "sequence": e.sequence,
                        "run_id": e.run_id.to_string(),
                        "kind": e.kind,
                        "payload": e.payload_json,
                        "occurred_at": e.occurred_at.to_rfc3339(),
                    })
                })
                .collect();
            Json(json!({ "events": rows }))
        }
        Err(e) => Json(json!({ "error": e.to_string() })),
    }
}

// ------------------------------------------------------------------ models

async fn models(State(state): State<Arc<ControlPlaneState>>) -> impl IntoResponse {
    let config = &state.config;
    let (lm, ollama) = tokio::join!(
        probe_models(ProviderKind::LmStudio, &config.lm_studio_url),
        probe_models(ProviderKind::Ollama, &config.ollama_url),
    );
    Json(json!({
        "providers": [lm, ollama],
        "note": "Discovery lists operator-configured local providers only; no data leaves the machine.",
    }))
}

async fn probe_models(kind: ProviderKind, base_url: &str) -> Value {
    match discovery::discover(kind, base_url, None).await {
        Ok(models) => {
            let models: Vec<Value> = models
                .iter()
                .map(|m| {
                    json!({
                        "model_id": m.model_id,
                        "model_type": m.model_type,
                        "ctx_tokens": m.ctx_tokens,
                        "vision": m.vision,
                        "loaded": m.loaded,
                    })
                })
                .collect();
            json!({ "provider": kind.as_str(), "reachable": true, "models": models })
        }
        Err(e) => json!({
            "provider": kind.as_str(),
            "reachable": false,
            "models": [],
            "detail": e.to_string(),
        }),
    }
}

// ------------------------------------------------------------------ agents

async fn agents() -> impl IntoResponse {
    Json(json!({
        "contract": {
            "clamp": {
                "context_overhead_factor": clamp::CONTEXT_OVERHEAD_FACTOR,
                "context_safety_factor": clamp::CONTEXT_SAFETY_FACTOR,
                "browser_use_default_max_context_chars": clamp::BROWSER_USE_DEFAULT_MAX_CONTEXT_CHARS,
            },
            "dialects": ["openai", "ollama", "lmstudio"],
            "worker_modules": [
                "worker", "agent_runner", "browser_options", "clamp", "ipc",
                "ipc_client", "judge", "local_search", "model_factory",
                "qualification", "search_backends", "telemetry", "version_check",
            ],
            "roles": ["browser agent", "judge (task success judgement)"],
        },
        "note": "The M1 agent is the IPC-driven host worker; agent definitions/dashboards grow in M2.",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ServerMeta;
    use storage::migrations;

    fn state() -> (Arc<ControlPlaneState>, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Db::open_in_memory().expect("db");
        migrations::apply(&db).expect("migrations");
        let config = ControlPlaneConfig {
            data_root: dir.path().to_path_buf(),
            browsers_cache_root: dir.path().join("browsers-cache"),
            chromium_path: Some(dir.path().join("chromium-missing")),
            worker_dir: Some(dir.path().join("host_worker")),
            uv: Some(dir.path().join("uv-stub")),
            lm_studio_url: "http://127.0.0.1:9".to_string(), // unreachable port
            ollama_url: "http://127.0.0.1:9".to_string(),
            browser_session_timeout_secs: 3_600,
            share_ttl_secs: 86_400,
            captcha_solver_url: None,
            sandbox_mode: policy_security::SandboxMode::TrustedHost,
            egress_proxy_enabled: false,
        };
        (
            Arc::new(ControlPlaneState {
                auth: crate::auth::AuthConfig::off(),
                api_key: Default::default(),
                db: Arc::new(db),
                browser_rt: crate::v4b::BrowserRuntimeState::from_config(&config),
                config,
                meta: ServerMeta::current(),
                secrets: Default::default(),
                step_runner: None,
                task_runner: None,
                slot_scheduler: Default::default(),
            }),
            dir,
        )
    }

    fn config_for_check() -> ControlPlaneConfig {
        ControlPlaneConfig {
            data_root: std::env::temp_dir().join("lbap-diag-check"),
            browsers_cache_root: std::env::temp_dir().join("lbap-diag-check-cache"),
            chromium_path: None,
            worker_dir: None,
            uv: None,
            lm_studio_url: "http://127.0.0.1:9".to_string(),
            ollama_url: "http://127.0.0.1:9".to_string(),
            browser_session_timeout_secs: 3_600,
            share_ttl_secs: 86_400,
            captcha_solver_url: None,
            sandbox_mode: policy_security::SandboxMode::TrustedHost,
            egress_proxy_enabled: false,
        }
    }

    #[tokio::test]
    async fn diagnostics_reports_each_check_honestly() {
        // Reserve a real listening port BEFORE building state so the
        // config is born correct (Arc state is shared, not mutated).
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Db::open_in_memory().expect("db");
        migrations::apply(&db).expect("migrations");
        let config = ControlPlaneConfig {
            data_root: dir.path().to_path_buf(),
            browsers_cache_root: dir.path().join("browsers-cache"),
            chromium_path: Some(dir.path().join("chromium-missing")),
            worker_dir: Some(dir.path().join("host_worker")),
            uv: Some(dir.path().join("uv-stub")),
            lm_studio_url: format!("http://127.0.0.1:{port}"),
            ollama_url: "http://127.0.0.1:9".to_string(),
            browser_session_timeout_secs: 3_600,
            share_ttl_secs: 86_400,
            captcha_solver_url: None,
            sandbox_mode: policy_security::SandboxMode::TrustedHost,
            egress_proxy_enabled: false,
        };
        let state = Arc::new(ControlPlaneState {
            auth: crate::auth::AuthConfig::off(),
            api_key: Default::default(),
            db: Arc::new(db),
            browser_rt: crate::v4b::BrowserRuntimeState::from_config(&config),
            config,
            meta: ServerMeta::current(),
            secrets: Default::default(),
            step_runner: None,
            task_runner: None,
            slot_scheduler: Default::default(),
        });
        std::fs::create_dir_all(dir.path().join("host_worker")).expect("worker dir");
        std::fs::write(dir.path().join("host_worker/worker.py"), "# worker").expect("worker");

        let doc = diagnostics_payload(&state).await;
        let checks = doc["checks"].as_array().expect("checks");
        let ids: Vec<&str> = checks.iter().filter_map(|c| c["id"].as_str()).collect();
        for id in [
            "meta",
            "data_dir",
            "browsers_cache",
            "chromium",
            "worker",
            "lm_studio",
            "ollama",
        ] {
            assert!(ids.contains(&id), "missing check {id}");
        }
        let by_id = |id: &str| {
            checks
                .iter()
                .find(|c| c["id"] == id)
                .expect("check")
                .clone()
        };
        assert_eq!(by_id("data_dir")["status"], "ok");
        assert_eq!(
            by_id("browsers_cache")["status"],
            "ok",
            "ADR-026: BrowserRuntimeState::from_config creates the cache root at startup"
        );
        let uncreatable = ControlPlaneConfig {
            browsers_cache_root: dir.path().join("not-a-dir/file/browsers-cache"),
            ..config_for_check()
        };
        let check = check_browser_cache(&uncreatable);
        assert_eq!(check.status, "warn", "uncreatable cache root is a warn");
        assert!(
            check.detail.contains("created on first install"),
            "detail explains remediation"
        );
        assert_eq!(
            by_id("chromium")["status"],
            "warn",
            "missing chromium is a warn (setup can install), required"
        );
        assert_eq!(
            by_id("worker")["status"],
            "ok",
            "worker.py + injected uv → ok (no PATH dependence)"
        );
        // A missing uv on a required check degrades to warn, honestly.
        let no_uv = {
            let mut config = ControlPlaneConfig {
                uv: None,
                ..state.config.clone()
            };
            // Reuse the same tempdir but a distinct worker dir.
            config.worker_dir = Some(dir.path().join("host_worker"));
            let doc = diagnostics_payload(&ControlPlaneState {
                auth: crate::auth::AuthConfig::off(),
                api_key: Default::default(),
                db: Arc::clone(&state.db),
                browser_rt: crate::v4b::BrowserRuntimeState::from_config(&config),
                config,
                meta: state.meta.clone(),
                secrets: Default::default(),
                step_runner: None,
                task_runner: None,
                slot_scheduler: Default::default(),
            })
            .await;
            doc["checks"]
                .as_array()
                .expect("checks")
                .iter()
                .find(|c| c["id"] == "worker")
                .expect("worker check")
                .clone()
        };
        assert_eq!(
            no_uv["status"], "warn",
            "worker.py without uv must warn, not silently pass"
        );
        assert_eq!(
            by_id("lm_studio")["status"],
            "ok",
            "a live listener must be reachable"
        );
        assert_eq!(
            by_id("ollama")["status"],
            "warn",
            "port 9 is unreachable → warn"
        );
        assert_eq!(doc["ready"], false, "required chromium warn blocks ready");
    }

    #[tokio::test]
    async fn runs_profile_session_endpoints_serve_real_rows() {
        let (state, _dir) = state();
        let profile = ProfileStore::create(&state.db, "ops", storage::ChromeKind::ManagedChromium)
            .expect("create");
        let session = LbapId::generate();
        ProfileStore::link_session(&state.db, profile.id, session, 2).expect("link");
        let run = RunStore::create(&state.db, LbapId::generate(), session, None)
            .expect("run")
            .record;
        EventStore::append_for_run(
            &state.db,
            run.id,
            core_domain::EventKind::RunCreated,
            json!({"step": 0}),
        )
        .expect("event");

        let viewer =
            crate::attach::detached_viewer_state(browser_runtime::input_dispatch::Viewport {
                width: 1280,
                height: 720,
            });
        let router = build_router(Arc::clone(&state), viewer);
        use axum::body::Body;
        use axum::http::Request;
        use tower::ServiceExt;

        let res = router
            .clone()
            .oneshot(
                Request::get("/api/v1/profiles")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("res");
        let body: Value = serde_json::from_slice(
            &axum::body::to_bytes(res.into_body(), 1 << 20)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(body["profiles"][0]["name"], "ops");
        assert_eq!(body["profiles"][0]["live_sessions"], 1);

        let res = router
            .clone()
            .oneshot(
                Request::get("/api/v1/sessions")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("res");
        let body: Value = serde_json::from_slice(
            &axum::body::to_bytes(res.into_body(), 1 << 20)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(body["sessions"][0]["session_id"], session.to_string());

        let res = router
            .clone()
            .oneshot(
                Request::get(format!("/api/v1/runs?project={}", run.project_id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("res");
        let body: Value = serde_json::from_slice(
            &axum::body::to_bytes(res.into_body(), 1 << 20)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(body["runs"][0]["id"], run.id.to_string());

        let res = router
            .clone()
            .oneshot(
                Request::get(format!("/api/v1/runs/{}", run.id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("res");
        let body: Value = serde_json::from_slice(
            &axum::body::to_bytes(res.into_body(), 1 << 20)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(body["run_status"], "created");

        let res = router
            .clone()
            .oneshot(
                Request::get(format!("/api/v1/runs/{}/events", run.id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("res");
        let body: Value = serde_json::from_slice(
            &axum::body::to_bytes(res.into_body(), 1 << 20)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(body["events"][0]["kind"], "run_created");

        // Unknown run → typed error, not a crash.
        let res = router
            .oneshot(
                Request::get(format!("/api/v1/runs/{}", LbapId::generate()))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("res");
        let body: Value = serde_json::from_slice(
            &axum::body::to_bytes(res.into_body(), 1 << 20)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(body["error"], "run not found");
    }

    #[tokio::test]
    async fn models_and_agents_serve_contract_facts() {
        let (state, _dir) = state();
        let viewer =
            crate::attach::detached_viewer_state(browser_runtime::input_dispatch::Viewport {
                width: 1280,
                height: 720,
            });
        let router = build_router(state, viewer);
        use axum::body::Body;
        use axum::http::Request;
        use tower::ServiceExt;

        // Providers are unreachable (port 9) → reachable=false, no models,
        // and the endpoint must NOT error out.
        let res = router
            .clone()
            .oneshot(Request::get("/api/v1/models").body(Body::empty()).unwrap())
            .await
            .expect("res");
        let body: Value = serde_json::from_slice(
            &axum::body::to_bytes(res.into_body(), 1 << 20)
                .await
                .unwrap(),
        )
        .unwrap();
        for provider in body["providers"].as_array().expect("providers") {
            assert_eq!(provider["reachable"], false);
            assert_eq!(provider["models"].as_array().unwrap().len(), 0);
        }

        let res = router
            .clone()
            .oneshot(Request::get("/api/v1/agents").body(Body::empty()).unwrap())
            .await
            .expect("res");
        let body: Value = serde_json::from_slice(
            &axum::body::to_bytes(res.into_body(), 1 << 20)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            body["contract"]["clamp"]["context_overhead_factor"],
            clamp::CONTEXT_OVERHEAD_FACTOR
        );
        assert!(
            body["contract"]["worker_modules"]
                .as_array()
                .expect("modules")
                .len()
                >= 10
        );

        let res = router
            .oneshot(
                Request::get("/api/v1/browsers")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("res");
        let body: Value = serde_json::from_slice(
            &axum::body::to_bytes(res.into_body(), 1 << 20)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(body["found"], false, "missing binary reported honestly");
        assert_eq!(body["defaults"]["headless"], true);
    }
}
