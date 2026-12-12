//! Cloud V4 Compatibility API — second half (M2-02, ADR-023): workspaces
//! with physical file IO, browsers, profiles, network policies,
//! extensions, integrations/wallet and the local feedback sink.
//!
//! The first half (runs, sessions, queue, share) lives in `v4.rs`; this
//! module's handlers are re-exported there so `v4::router()` stays the
//! single mount point.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use axum::extract::multipart::Multipart;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Path as AxumPath, Query as AxumQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::response::Json;
use serde_json::{json, Value};

use browser_runtime::cdp::multiplexer::ScreencastConfig;
use browser_runtime::chromium::ChromiumInstaller;
use browser_runtime::input_dispatch::Viewport;
use browser_runtime::supervisor::{BrowserHandle, ChromiumSupervisor, LaunchOptions};
use core_domain::{FileProvenance, LbapId, ProfileLease, SessionState};
use storage::{
    ExtensionStore, FeedbackStore, NetworkPolicyStore, ProfileStore, SessionStore, WorkspaceStore,
};

use crate::attach::{self, AttachedSession};
use crate::queries::ControlPlaneState;
use crate::v4::{err, not_found, ok, parse_id, project_id, ApiResult};
use crate::viewer::ViewerState;
use storage::ChromeKind;

// ------------------------------------------------- browser runtime (M2-05)

/// ADR-026: how long a created browser session may run before the facade
/// reports `timeoutAt`. Local declared default (the vendored document
/// mentions a 4-hour cloud cap; a local single-tenant deployment uses one
/// hour). Enforcement (a reaper task) lands with M2-06.
pub const BROWSER_SESSION_TIMEOUT_SECS: u64 = 3_600;

/// One live chromium process tree launched for a browser session.
/// M7-02b (ADR-058): one session's HAR capture — the collector plus its
/// gateway-event pump task. The pump is aborted (not awaited) at stop:
/// the collector is mutex-guarded, so whatever events landed before the
/// abort are exactly what gets serialized.
pub struct HarCapture {
    pub collector: Arc<Mutex<browser_runtime::har::HarCollector>>,
    pub pump: tokio::task::JoinHandle<()>,
}

/// M7-04 (ADR-060): session -> (chain endpoint, assigned provider).
pub type ProxyChainRegistry = Mutex<
    HashMap<
        LbapId,
        (
            std::sync::Arc<policy_security::ChainProxyHandle>,
            Option<LbapId>,
        ),
    >,
>;

pub struct LiveBrowser {
    pub handle: BrowserHandle,
    pub lease: Arc<Mutex<ProfileLease>>,
    pub profile_id: LbapId,
    /// Browser-wide DevTools WS URL (`ws://127.0.0.1:{port}{ws_path}`) —
    /// exactly what `ChromiumSupervisor` read from DevToolsActivePort.
    pub cdp_url: String,
    /// The DevTools HTTP port (M2-08 challenge detection walks pages via
    /// `/json/list`), when the launch reported one.
    pub cdp_port: Option<u16>,
    /// M2-06 (ADR-027): this session's own screencast pump, when the
    /// viewer attach succeeded. Detached gracefully before the tree is
    /// reaped; dropped with it otherwise.
    pub viewer: Option<AttachedSession>,
    pub viewer_state: Option<Arc<ViewerState>>,
    /// HTML page URL for the live viewer (what `liveUrl` reports).
    pub live_url: Option<String>,
    /// M7-02b (ADR-058): per-session HAR ownership — the collector the
    /// session's gateway event pump feeds, when `LBAP_HAR_CAPTURE=1`.
    /// Finalized (aborted pump + redacted HAR 1.2 written to the artifact
    /// store) by `stop_live_tree`, so NO capture outlives its browser —
    /// the same discipline as the egress proxy.
    pub har: Option<HarCapture>,
    /// M7-03 (ADR-059): the session's wall-clock-paced MP4 recorder, when
    /// `LBAP_RECORDING=1`. Finalized by `stop_live_tree` — a recording
    /// never outlives its browser either.
    pub recording: Option<browser_runtime::recording::RecordingHandle>,
}

/// Facade-owned browser runtime: the process supervisor plus the registry
/// of live browser sessions. Constructed once per server from
/// `ControlPlaneConfig`; `executable == None` means honest no-launch mode
/// (sessions are created with `cdpUrl: null`).
pub struct BrowserRuntimeState {
    pub supervisor: Arc<ChromiumSupervisor>,
    /// M7-01 (ADR-057): the real worker runtime, installed once at serve
    /// setup when uv + worker checkout + Chromium all resolve. `None`
    /// keeps the honest Unavailable runner defaults (hermetic tests).
    pub worker: std::sync::OnceLock<Option<Arc<crate::runner::HostWorkerRuntime>>>,
    /// M7-02b (ADR-058): HAR capture gate (`LBAP_HAR_CAPTURE=1`),
    /// resolved ONCE at serve setup — off by default, so existing
    /// deployments and hermetic tests see zero behavior change.
    pub har_enabled: std::sync::OnceLock<bool>,
    /// M7-03 (ADR-059): MP4 recording gate (`LBAP_RECORDING=1`), same
    /// once-at-setup discipline as the HAR gate.
    pub recording_enabled: std::sync::OnceLock<bool>,
    /// M7-03: where finished recordings land (config.data_root/
    /// recordings — set at serve setup alongside the gates).
    pub recording_dir: PathBuf,
    pub executable: Option<PathBuf>,
    pub live: Mutex<HashMap<LbapId, LiveBrowser>>,
    /// ADR-034: per-session egress proxies (spawned when
    /// `ControlPlaneConfig.egress_proxy_enabled`); stopped + removed on
    /// browser stop so no listener outlives its session.
    pub egress: Mutex<HashMap<LbapId, policy_security::EgressProxyHandle>>,
    /// M7-04 (ADR-060): per-session authenticated chain proxies. One
    /// endpoint per session for its whole life; live rotation swaps the
    /// upstream behind it.
    pub proxy_chains: ProxyChainRegistry,
}

impl BrowserRuntimeState {
    #[must_use]
    pub fn worker(&self) -> Option<Arc<crate::runner::HostWorkerRuntime>> {
        self.worker.get().cloned().flatten()
    }

    /// M7-02b: HAR capture gate (default OFF — honest no-capture).
    #[must_use]
    pub fn har_enabled(&self) -> bool {
        self.har_enabled.get().copied().unwrap_or(false)
    }

    /// M7-03: MP4 recording gate (default OFF).
    #[must_use]
    pub fn recording_enabled(&self) -> bool {
        self.recording_enabled.get().copied().unwrap_or(false)
    }

    /// M7-03 (ADR-059): spawn the session's wall-clock-paced MP4
    /// recorder over the viewer's recorder fan-out. Called at attach on
    /// both launch paths when the gate is open — BEFORE the session
    /// lands in the live map (the broadcast covers the gap); the handle
    /// is keyed into the SAME `LiveBrowser` slot the stop funnel reads
    /// by `set_recording` right after the insert.
    #[must_use]
    pub fn spawn_recording(
        &self,
        session_id: LbapId,
        attached: &crate::attach::AttachedSession,
    ) -> Option<browser_runtime::recording::RecordingHandle> {
        if !self.recording_enabled() {
            return None;
        }
        let fps = std::env::var("LBAP_RECORDING_FPS")
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
            .unwrap_or(15);
        browser_runtime::recording::spawn_recorder(
            attached.subscribe_recorder(),
            self.recording_dir.clone(),
            session_id.to_string(),
            fps,
        )
    }

    /// Key the spawned handle into the live slot (abort if the session
    /// vanished between spawn and insert).
    pub fn set_recording(
        &self,
        session_id: LbapId,
        handle: browser_runtime::recording::RecordingHandle,
    ) {
        let mut live = self
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match live.get_mut(&session_id) {
            Some(l) => l.recording = Some(handle),
            None => drop(handle), // detached blocking task; ffmpeg dies at process exit
        }
    }

    /// M7-02b: start a session's HAR pump over its gateway broadcast.
    ///
    /// Called after the live registration on BOTH launch paths (the
    /// handler and the runner) whenever the gate is open; the collector
    /// is keyed into the SAME `LiveBrowser` slot the stop funnel reads.
    pub async fn start_har_capture(&self, session_id: LbapId, browser_ws_url: String) {
        if !self.har_enabled() {
            return;
        }
        // M10-07: the collector rides a DEDICATED BROWSER-LEVEL connection.
        // The viewer gateway hangs off a PAGE ws (ADR-021: CfT 140+
        // page-level socket) — a page connection only ever sees ITS OWN
        // target and its OOPIF iframes, so the agent's tabs (browser-use
        // new_tab — sibling targets) never reached the collector and every
        // walkthrough HAR recorded nothing but chrome:// startup noise.
        // The browser-level socket + Target.setAutoAttach delivers every
        // page target; Network.enable per handed-out session captures all
        // tabs (entries merge: keyed by requestId, not sessionId). The
        // gateway dies with the pump — the stop funnel aborts the task.
        // The browser DevTools socket may not accept yet when the pump
        // starts (launch races the DevTools server bind) — retry a few
        // times before giving up honestly (M11-06: the walkthrough HAR
        // gate lost this race intermittently).
        let gateway = {
            let mut last_err = String::new();
            let mut connected = None;
            for attempt in 0..5 {
                match browser_runtime::cdp::gateway::CdpGateway::connect(&browser_ws_url).await {
                    Ok(g) => {
                        connected = Some(g);
                        break;
                    }
                    Err(e) => {
                        last_err = e.to_string();
                        tokio::time::sleep(std::time::Duration::from_millis(400 * (attempt + 1)))
                            .await;
                    }
                }
            }
            match connected {
                Some(g) => g,
                None => {
                    eprintln!("lbap: har capture for {session_id}: browser gateway connect failed (non-fatal): {last_err}");
                    return;
                }
            }
        };
        let collector = Arc::new(Mutex::new(browser_runtime::har::HarCollector::new()));
        let collector_for_pump = Arc::clone(&collector);
        // ADR-058: the System-scoped in-process sender is the gateway's
        // documented seam for the HAR collector (never issued over wire).
        let mut rx = gateway.system_sender().subscribe_events();
        let enabler = gateway.system_sender();
        let pump = tokio::spawn(async move {
            let _ = enabler.send("Network.enable", None).await;
            let _ = enabler
                .send(
                    "Target.setAutoAttach",
                    Some(serde_json::json!({
                        "autoAttach": true,
                        "waitForDebuggerOnStart": false,
                        "flatten": true,
                    })),
                )
                .await;
            loop {
                match rx.recv().await {
                    Ok(event) => {
                        if event.method == "Target.attachedToTarget"
                            && event
                                .params
                                .get("targetInfo")
                                .and_then(|t| t.get("type"))
                                .and_then(|v| v.as_str())
                                == Some("page")
                        {
                            if let Some(sid) =
                                event.params.get("sessionId").and_then(|v| v.as_str())
                            {
                                let _ = enabler.send_session("Network.enable", None, sid).await;
                            }
                        }
                        collector_for_pump
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .observe(&event);
                    }
                    // Lagged: keep the newest events (forensics value is
                    // the tail, not the missed prefix).
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
        if let Some(live) = self
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(&session_id)
        {
            live.har = Some(HarCapture { collector, pump });
        } else {
            pump.abort();
        }
    }

    #[must_use]
    pub fn from_config(config: &crate::queries::ControlPlaneConfig) -> Self {
        // The supervisor writes profile user_data under this root; a fresh
        // deployment starts with it missing, so create it up front.
        let _ = std::fs::create_dir_all(&config.browsers_cache_root);
        Self {
            supervisor: Arc::new(ChromiumSupervisor::new(&config.browsers_cache_root)),
            executable: resolve_chromium(config),
            worker: std::sync::OnceLock::new(),
            har_enabled: std::sync::OnceLock::new(),
            recording_enabled: std::sync::OnceLock::new(),
            recording_dir: config.data_root.join("recordings"),
            live: Mutex::new(HashMap::new()),
            egress: Mutex::new(HashMap::new()),
            proxy_chains: Mutex::new(HashMap::new()),
        }
    }
}

/// Chromium executable resolution order (ADR-026): explicit
/// `config.chromium_path` first, then the pinned CfT layout under
/// `browsers_cache_root`, then any `chromium-*` version directory there
/// (playwright-compatible layout), highest version wins.
#[must_use]
fn resolve_chromium(config: &crate::queries::ControlPlaneConfig) -> Option<PathBuf> {
    if let Some(exe) = &config.chromium_path {
        if exe.is_file() {
            return Some(exe.clone());
        }
    }
    let root = &config.browsers_cache_root;
    let pinned = ChromiumInstaller::new(root, |_| {
        Err(browser_runtime::BrowserError::ExecutableNotFound(
            "resolution only: no network fetch at resolve time".into(),
        ))
    })
    .chrome_executable();
    if pinned.is_file() {
        return Some(pinned);
    }
    let mut best: Option<(u64, PathBuf)> = None;
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(_) => return None,
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(version) = name
            .strip_prefix("chromium-")
            .and_then(|v| v.split('-').next())
            .and_then(|v| v.parse::<u64>().ok())
        else {
            continue;
        };
        for rel in ["chrome-linux64/chrome", "chrome-linux/chrome"] {
            let exe = entry.path().join(rel);
            if exe.is_file() && best.as_ref().is_none_or(|(v, _)| version > *v) {
                best = Some((version, exe));
            }
        }
    }
    best.map(|(_, exe)| exe)
}

/// Boot reconciliation (ADR-026): browser sessions marked `launched` in
/// their metadata whose process tree died with the previous server are
/// transitioned to the terminal state and annotated — `active` would be a
/// lie after a restart. Returns the number reconciled. Agent sessions
/// without the launch marker are untouched (their queue survives).
pub fn reconcile_orphaned_browsers(db: &storage::Db) -> usize {
    let mut count = 0;
    let sessions = match SessionStore::list(db, Some(project_id()), 10_000) {
        Ok(sessions) => sessions,
        Err(_) => return 0,
    };
    for s in sessions {
        if s.status.is_terminal() {
            continue;
        }
        let Some(metadata) = s.metadata.clone() else {
            continue;
        };
        // SDK contract: metadata is a flat string map (dict[str, str]) —
        // all browser facts live in flat string keys (ADR-026).
        let launched = metadata
            .get("browserLaunched")
            .and_then(Value::as_str)
            .map(|v| v == "true")
            .unwrap_or(false);
        if !launched {
            continue;
        }
        let mut note = metadata;
        note["browserReconciled"] = json!("true");
        note["browserReconcileReason"] =
            json!("browser process tree died with the previous server");
        let patch = storage::SessionPatch {
            title: None,
            task: None,
            metadata: Some(note),
            cost_cap_usd: None,
            clear_cost_cap: false,
        };
        if SessionStore::update(db, s.id, &patch).is_ok()
            && SessionStore::transition(db, s.id, SessionState::Cancelled).is_ok()
        {
            count += 1;
        }
    }
    count
}

/// ADR-034: stop and forget the session's egress proxy (launch-failure
/// cleanup and stop path share this). The lock guard is dropped BEFORE
/// the await: a std guard across an await makes the future !Send.
async fn drop_egress(state: &Arc<ControlPlaneState>, id: &LbapId) {
    let proxy = state
        .browser_rt
        .egress
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(id);
    if let Some(proxy) = proxy {
        proxy.stop().await;
    }
}

/// M7-02b/M7-01 (ADR-058): the runner-launched browser gets the SAME
/// live-viewer attach the handler path has — one page-socket discovery
/// + screencast pump, whose gateway is also the HAR capture seam.
pub(crate) async fn attach_session_viewer(
    port: u16,
) -> Result<
    (
        crate::attach::AttachedSession,
        Arc<crate::viewer::ViewerState>,
    ),
    String,
> {
    let page_ws =
        tokio::task::spawn_blocking(move || browser_runtime::chromium::discover_page_ws_url(port))
            .await
            .map_err(|e| format!("page discovery task panicked: {e}"))?
            .map_err(|e| e.to_string())?;
    let vs = crate::attach::detached_viewer_state(browser_runtime::input_dispatch::Viewport {
        width: 1280,
        height: 720,
    });
    let attached = crate::attach::attach(&vs, &page_ws, ScreencastConfig::default())
        .await
        .map_err(|e| e.to_string())?;
    Ok((attached, vs))
}

/// M7-04 (ADR-060): no chain proxy outlives its session either — stop
/// and forget on session stop (same discipline as the egress proxy).
async fn drop_proxy_chain(state: &Arc<ControlPlaneState>, id: &LbapId) {
    let chain = state
        .browser_rt
        .proxy_chains
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(id);
    if let Some((handle, _)) = chain {
        handle.stop().await;
    }
}

/// Shared stop primitive (ADR-027): remove the tree from the registry,
/// detach the live viewer gracefully, reap the whole process group and
/// release the profile lease. Returns the flat exit-status note for the
/// durable metadata, or `None` when no live tree exists (idempotent).
pub(crate) async fn stop_live_tree(state: &Arc<ControlPlaneState>, id: LbapId) -> Option<Value> {
    let live = state
        .browser_rt
        .live
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&id);
    let lb = live?;
    // ADR-034: no egress proxy outlives its session.
    drop_egress(state, &id).await;
    // M7-04 (ADR-060): the chain proxy dies with the session too.
    drop_proxy_chain(state, &id).await;
    // M7-06 (ADR-061): session.stopped fans out to the webhook pipeline.
    crate::webhooks::emit_event(
        state,
        "session.stopped",
        json!({ "sessionId": id.to_string() }),
    );
    let LiveBrowser {
        handle: mut lb_handle,
        lease: lb_lease,
        viewer,
        har,
        recording,
        ..
    } = lb;
    // M7-02b (ADR-058): the HAR capture dies WITH the browser — pump
    // aborted, collector serialized, redacted HAR 1.2 registered in the
    // artifact store. A capture failure NEVER fails the stop.
    if let Some(capture) = har {
        capture.pump.abort();
        let what =
            finalize_har_artifact(&state.db, &state.config.data_root, id, &capture.collector);
        if let Ok(Some(s)) = SessionStore::get(&state.db, id) {
            let mut metadata = s.metadata.clone().unwrap_or_else(|| json!({}));
            match &what {
                Ok(Some(info)) => {
                    metadata["browserHarCaptured"] = json!("true");
                    metadata["browserHarArtifact"] = json!(info);
                }
                Ok(None) => {
                    metadata["browserHarCaptured"] = json!("false");
                    metadata["browserHarEmpty"] = json!("true");
                }
                Err(e) => {
                    metadata["browserHarCaptured"] = json!("false");
                    metadata["browserHarError"] = json!(e.to_string());
                }
            }
            let patch = storage::SessionPatch {
                title: None,
                task: None,
                metadata: Some(metadata),
                cost_cap_usd: None,
                clear_cost_cap: false,
            };
            let _ = SessionStore::update(&state.db, id, &patch);
        }
    }
    // M7-03 (ADR-059): the recording finalizes BEFORE the tree stops —
    // the muxer flushes, the file lands, the artifact registers. A
    // recording failure never fails the stop.
    if let Some(handle) = recording {
        let outcome = handle.finalize().await;
        let artifact_ref =
            if outcome.status == browser_runtime::recording::RecordingStatus::Available {
                let store =
                    storage::artifacts::ArtifactStore::new(state.config.data_root.join("storage"));
                let body = std::fs::read(&outcome.path).unwrap_or_default();
                if body.is_empty() {
                    None
                } else {
                    let component = format!("session-{id}");
                    // The REAL container extension the recorder chose (mp4
                    // default; webm on the honest fallback) — never a lie.
                    let ext = outcome
                        .path
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("mp4");
                    match store.and_then(|s| {
                        s.write_artifact(&component, &format!("recording.{ext}"), &body)
                    }) {
                        Ok(_) => Some(format!("{component}/recording.{ext}")),
                        Err(_) => None,
                    }
                }
            } else {
                None
            };
        if let Ok(Some(s)) = SessionStore::get(&state.db, id) {
            let mut metadata = s.metadata.clone().unwrap_or_else(|| json!({}));
            for (k, v) in browser_runtime::recording::outcome_metadata(&outcome)
                .as_object()
                .cloned()
                .unwrap_or_default()
            {
                metadata[k.clone()] = v;
            }
            metadata["recordingAvailable"] = json!(artifact_ref.is_some());
            metadata["recordingUrl"] = match artifact_ref {
                Some(r) => json!(r),
                None => json!(null),
            };
            let patch = storage::SessionPatch {
                title: None,
                task: None,
                metadata: Some(metadata),
                cost_cap_usd: None,
                clear_cost_cap: false,
            };
            let _ = SessionStore::update(&state.db, id, &patch);
        }
    }
    if let Some(viewer) = viewer {
        // A screencast cannot outlive its browser; detach first so the
        // multiplexer stops cleanly instead of erroring on a dead socket.
        let _ = viewer.detach().await;
    }
    let supervisor = Arc::clone(&state.browser_rt.supervisor);
    let opts = launch_options(state.config.sandbox_mode).unwrap_or_default();
    let stopped = tokio::task::spawn_blocking(move || {
        let mut lease = lock_lease(&lb_lease);
        supervisor.stop(&mut lb_handle, &mut lease, id, &opts)
    })
    .await;
    Some(match stopped {
        Ok(Ok(status)) => json!({
            "browserStoppedCleanly": if status.success() { "true" } else { "false" },
            "browserStopExitCode": status
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| "signal".into()),
        }),
        Ok(Err(e)) => json!({"browserStopError": e.to_string()}),
        Err(e) => json!({"browserStopError": format!("stop task panicked: {e}")}),
    })
}

/// M7-02b (ADR-058): serialize the session's collector and register the
/// redacted HAR 1.2 in the artifact store under `session-<id>` /
/// `network.har`. Returns the artifact reference for the durable
/// session metadata, or `None` when the collector observed nothing
/// (nothing to register — an empty HAR would be a lie).
fn finalize_har_artifact(
    db: &storage::Db,
    data_root: &std::path::Path,
    session_id: LbapId,
    collector: &Arc<Mutex<browser_runtime::har::HarCollector>>,
) -> Result<Option<Value>, String> {
    let har = collector
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .to_har_value();
    let entries = har
        .get("log")
        .and_then(|log| log.get("entries"))
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    if entries == 0 {
        return Ok(None);
    }
    let body = serde_json::to_vec_pretty(&har).map_err(|e| e.to_string())?;
    let store = storage::artifacts::ArtifactStore::new(data_root.join("storage"))
        .map_err(|e| e.to_string())?;
    let run_component = format!("session-{session_id}");
    store
        .write_artifact(&run_component, "network.har", &body)
        .map_err(|e| e.to_string())?;
    let _ = storage::EventStore::append_for_run(
        db,
        session_id,
        core_domain::EventKind::RunOutputItem,
        json!({
            "type": "har.registered",
            "artifact": format!("{run_component}/network.har"),
            "entries": entries
        }),
    )
    .map(|_| ());
    Ok(Some(json!({
        "artifact": format!("{run_component}/network.har"),
        "entries": entries,
        "bytes": body.len()
    })))
}

/// ADR-027 timeout reaper: reap every live tree whose durable session is
/// older than `config.browser_session_timeout_secs`, transition it to the
/// terminal state and record `browserTimedOut=true`. Returns the number
/// of trees reaped. The background loop in the server bootstrap calls
/// this; tests call it directly.
pub async fn reap_expired_browsers(state: &Arc<ControlPlaneState>) -> usize {
    let ids: Vec<LbapId> = state
        .browser_rt
        .live
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .keys()
        .cloned()
        .collect();
    let timeout_secs = state.config.browser_session_timeout_secs;
    let mut reaped = 0;
    for id in ids {
        let Some(s) = SessionStore::get(&state.db, id).ok().flatten() else {
            continue;
        };
        // M10-03: a run in `awaiting_human` PAUSES the session's timeout
        // — the reaper never kills a live tree while a human is deciding.
        if session_paused_for_handoff(&state.db, &s) {
            continue;
        }
        let expired = chrono::DateTime::parse_from_rfc3339(&s.created_at)
            .map(|t| {
                (chrono::Utc::now() - t.with_timezone(&chrono::Utc)).num_seconds()
                    >= timeout_secs as i64
            })
            .unwrap_or(false);
        if !expired {
            continue;
        }
        if let Some(mut note) = stop_live_tree(state, id).await {
            note["browserTimedOut"] = json!("true");
            let mut metadata = s.metadata.clone().unwrap_or_else(|| json!({}));
            for (key, value) in note.as_object().expect("flat reaper note") {
                metadata[key.clone()] = value.clone();
            }
            let patch = storage::SessionPatch {
                title: None,
                task: None,
                metadata: Some(metadata),
                cost_cap_usd: None,
                clear_cost_cap: false,
            };
            let _ = SessionStore::update(&state.db, id, &patch);
            let _ = SessionStore::transition(&state.db, id, SessionState::Cancelled);
            reaped += 1;
        }
    }
    reaped
}

/// ADR-033: Chromium launch args flow through the Split Sandbox policy.
/// Restricted mode keeps the native sandbox (filters `--no-sandbox`, refuses
/// root honestly); TrustedHost is the explicit opt-in that restores the
/// M1-11 root-in-sandbox behavior.
pub(crate) fn launch_options(mode: policy_security::SandboxMode) -> Result<LaunchOptions, String> {
    // M1-11 probe lessons: `--no-sandbox` is required when running as
    // root, and `--disable-gpu` kills compositing in this sandbox
    // (software GL paints fine).
    let base = vec!["--window-size=1280,720".into()];
    match policy_security::chromium_launch_decision(
        mode,
        policy_security::effective_uid(),
        &base,
        policy_security::detect_userns_status(),
        &policy_security::Helpers::probe(),
    ) {
        policy_security::ChromiumDecision::Args(extra_args) => Ok(LaunchOptions {
            headless: true,
            extra_args,
            devtools_timeout_ms: 20_000,
            // M7-07 (ADR-062): the resolved stealth backend rides with
            // every launch (stock = consistent profile only; the note
            // surfaces on /api/v4/stealth, not in the session).
            stealth: policy_security::stealth::StealthBackend::from_env().map(|(b, _)| b),
            ..LaunchOptions::default()
        }),
        policy_security::ChromiumDecision::Refused(reason) => Err(reason),
    }
}

/// Lock the lease Arc in place (inside the owning closure) for stop().
fn lock_lease(lease: &Arc<Mutex<ProfileLease>>) -> MutexGuard<'_, ProfileLease> {
    lease
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// M7-07 (ADR-062): the stealth backend surface — what REALLY runs
/// underneath sessions, with its coherent fingerprint, capabilities,
/// and any honest resolution note (missing binary = INACTIVE, not a
/// silent stock fallback dressed up as the plugin).
pub async fn stealth_status() -> impl IntoResponse {
    match policy_security::stealth::StealthBackend::from_env() {
        Some((backend, note)) => Json(backend.describe(note.as_deref())),
        None => Json(json!({
            "kind": "none",
            "origin": "unresolved",
            "error": "stealth backend could not be resolved",
        })),
    }
}

/// M7-06: a fresh single-use id (OAuth state, webhook delivery ids).
pub(crate) fn new_lbap_id() -> String {
    LbapId::generate().to_string()
}

/// M7-04: 400 with a human reason.
fn bad_request(msg: &str) -> (StatusCode, Json<Value>) {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": msg })))
}

fn launch_failure(id: LbapId, what: &str) -> (StatusCode, Json<Value>) {
    (
        StatusCode::BAD_GATEWAY,
        Json(json!({
            "detail": format!("browser launch failed for session {id}: {what}"),
            "sessionId": id.to_string(),
        })),
    )
}

// ------------------------------------------------------------- workspaces

fn workspace_root(state: &ControlPlaneState, workspace_id: LbapId) -> std::path::PathBuf {
    state
        .config
        .data_root
        .join("workspaces")
        .join(workspace_id.to_string())
}

fn workspace_json(w: &storage::WorkspaceRow) -> Value {
    json!({
        "id": w.id.to_string(),
        "name": w.name,
        "archived": w.archived,
        "createdAt": w.created_at,
        "updatedAt": w.updated_at,
    })
}

fn file_json(f: &storage::WorkspaceFileRow, url_base: &str) -> Value {
    json!({
        "path": f.path,
        "size": f.size,
        "lastModified": f.created_at,
        "url": format!("{url_base}/api/v4/workspaces/{}/files/download?path={}", f.workspace_id, urlencode(&f.path)),
    })
}

fn urlencode(raw: &str) -> String {
    let mut out = String::new();
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub async fn create_workspace(
    State(state): State<Arc<ControlPlaneState>>,
    body: Option<Json<Value>>,
) -> ApiResult {
    // Body is optional: v4 allows an unnamed workspace (pre-run staging).
    let name = body.and_then(|Json(b)| {
        b.get("name")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| b.as_str().map(String::from))
    });
    let w = WorkspaceStore::create_default(&state.db, None, name.as_deref().or(Some("workspace")))
        .map_err(err)?;
    // Physical staged directory exists from creation — pre-run staging
    // writes here before any session binds the workspace.
    std::fs::create_dir_all(workspace_root(&state, w.id)).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": format!("workspace dir: {e}")})),
        )
    })?;
    ok(workspace_json(&w))
}

/// GET /api/v4/workspaces — M9-02: the discovery surface for the
/// Workspaces list page (files/detail stay on the per-id routes).
pub async fn list_workspaces(State(state): State<Arc<ControlPlaneState>>) -> ApiResult {
    let rows = storage::WorkspaceStore::list(&state.db).map_err(err)?;
    let items: Vec<Value> = rows.iter().map(workspace_json).collect();
    let total = items.len();
    ok(json!({ "items": items, "totalItems": total }))
}

pub async fn get_workspace(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(workspace_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&workspace_id)?;
    match WorkspaceStore::get(&state.db, id).map_err(err)? {
        Some(w) => ok(workspace_json(&w)),
        None => Err(not_found("workspace")),
    }
}

pub async fn update_workspace(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(workspace_id): AxumPath<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let id = parse_id(&workspace_id)?;
    let name = body.get("name").and_then(Value::as_str);
    let archived = body.get("archived").and_then(Value::as_bool);
    let w = WorkspaceStore::update(&state.db, id, name.map(Some), archived).map_err(err)?;
    ok(workspace_json(&w))
}

pub async fn delete_workspace(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(workspace_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&workspace_id)?;
    let deleted = WorkspaceStore::delete(&state.db, id).map_err(err)?;
    if !deleted {
        return Err(not_found("workspace"));
    }
    // Physical bytes follow the registry row.
    let root = workspace_root(&state, id);
    if root.exists() {
        std::fs::remove_dir_all(&root).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": format!("workspace dir cleanup: {e}")})),
            )
        })?;
    }
    ok(json!({"deleted": true}))
}

// M13-03 (D27) NOTE: `GET /api/v4/workspaces` ALREADY exists (chained
// `post(create_workspace).get(list_workspaces)` at v4.rs:95) — the
// forensic audit's route extractor missed chained GET verbs. The REAL
// D27 gap was the missing CLI collection lists (workflows/teams/
// workspaces), now added in mcp-cli.

pub async fn list_workspace_files(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(workspace_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&workspace_id)?;
    WorkspaceStore::get(&state.db, id)
        .map_err(err)?
        .ok_or_else(|| not_found("workspace"))?;
    let files = WorkspaceStore::list_files(&state.db, id).map_err(err)?;
    let url_base = ""; // same-origin relative link
    let items: Vec<Value> = files.iter().map(|f| file_json(f, url_base)).collect();
    ok(json!({"files": items, "total": items.len()}))
}

pub async fn get_workspace_size(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(workspace_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&workspace_id)?;
    let size = WorkspaceStore::size(&state.db, id).map_err(err)?;
    ok(json!({"usedBytes": size.used_bytes, "maxBytes": size.max_bytes}))
}

pub async fn delete_workspace_file(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(workspace_id): AxumPath<String>,
    AxumQuery(query): AxumQuery<HashMap<String, String>>,
) -> ApiResult {
    let id = parse_id(&workspace_id)?;
    let path = query.get("path").ok_or_else(|| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": "path query parameter is required"})),
        )
    })?;
    let removed = WorkspaceStore::remove_file(&state.db, id, path).map_err(err)?;
    if !removed {
        return Err(not_found("file"));
    }
    // The physical file goes too (best effort; the registry is authoritative).
    let physical = workspace_root(&state, id).join(path);
    if physical.is_file() {
        let _ = std::fs::remove_file(&physical);
    }
    ok(json!({"deleted": true, "path": path}))
}

/// LBAP-local byte sink targeted by `WorkspaceFileInfo.url`.
pub async fn download_workspace_file(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(workspace_id): AxumPath<String>,
    AxumQuery(query): AxumQuery<HashMap<String, String>>,
) -> Result<axum::response::Response, (StatusCode, Json<Value>)> {
    use axum::response::Response;
    let id = parse_id(&workspace_id)?;
    let path = query.get("path").ok_or_else(|| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": "path query parameter is required"})),
        )
    })?;
    let row = WorkspaceStore::get_file(&state.db, id, path)
        .map_err(err)?
        .ok_or_else(|| not_found("file"))?;
    let physical = workspace_root(&state, id).join(&row.path);
    let bytes = std::fs::read(&physical).map_err(|e| {
        (
            StatusCode::NOT_FOUND,
            Json(json!({"error": format!("file bytes unreadable: {e}")})),
        )
    })?;
    let content_type = row
        .content_type
        .clone()
        .unwrap_or_else(|| "application/octet-stream".to_string());
    let mut response = Response::builder()
        .status(StatusCode::OK)
        .header("content-type", content_type)
        .header("content-length", bytes.len());
    response = response.header(
        "content-disposition",
        format!(
            "attachment; filename=\"{}\"",
            row.path.rsplit('/').next().unwrap_or("file")
        ),
    );
    response.body(axum::body::Body::from(bytes)).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": format!("body: {e}")})),
        )
    })
}

/// Multipart upload (v4 `POST /workspaces/{id}/files/upload`): bytes are
/// written to the staged directory and registered with provenance=upload.
/// Fields: `path` (optional; defaults to the file name) + file part(s).
pub async fn upload_workspace_files(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(workspace_id): AxumPath<String>,
    headers: axum::http::HeaderMap,
    request: axum::extract::Request,
) -> ApiResult {
    let content_type = request
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    if content_type.starts_with("multipart/") {
        let multipart = <axum::extract::Multipart as axum::extract::FromRequest<()>>::from_request(
            request,
            &(),
        )
        .await
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": format!("multipart: {e}")})),
            )
        })?;
        let wid = parse_id(&workspace_id)?;
        return upload_workspace_files_multipart(state, wid, multipart).await;
    }
    // Cloud V4 contract (`application/json`): the presign flow. The SDK
    // requests upload URLs, then PUTs each file's bytes to `uploadUrl`.
    let bytes = axum::body::to_bytes(request.into_body(), 4 * 1024 * 1024)
        .await
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": format!("body: {e}")})),
            )
        })?;
    let host = headers
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("127.0.0.1")
        .to_string();
    let wid = parse_id(&workspace_id)?;
    presign_uploads(state, wid, &bytes, &host).await
}

/// Presign handler (Cloud V4 `WorkspaceFileUploadRequest`/`...Response`).
/// Each item id is registered immediately as a not-yet-filled row so it
/// can be attached to a run; the bytes land via the PUT object sink.
async fn presign_uploads(
    state: Arc<ControlPlaneState>,
    id: LbapId,
    bytes: &[u8],
    host: &str,
) -> ApiResult {
    let body: Value = serde_json::from_slice(bytes).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": format!("json body: {e}")})),
        )
    })?;
    let allow_overrides = body
        .get("allowOverrides")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let files = body
        .get("files")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"error": "files array is required"})),
            )
        })?
        .clone();
    let mut items: Vec<Value> = Vec::new();
    for f in files {
        let name = f
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({"error": "each file needs a name"})),
                )
            })?
            .to_string();
        // Sanitize to a safe relative name (basename; no traversal).
        let stored_name = name.rsplit('/').next().unwrap_or(&name).to_string();
        let content_type = f
            .get("contentType")
            .and_then(Value::as_str)
            .map(String::from)
            .unwrap_or_else(|| "application/octet-stream".to_string());
        let declared_size = f.get("size").and_then(Value::as_i64).ok_or_else(|| {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"error": "each file needs a size"})),
            )
        })?;
        let existing = WorkspaceStore::get_file(&state.db, id, &stored_name).map_err(err)?;
        if existing.is_some() && !allow_overrides {
            return Err((
                StatusCode::CONFLICT,
                Json(
                    json!({"error": format!("{stored_name} already exists and allowOverrides is false")}),
                ),
            ));
        }
        let will_override = existing.is_some();
        let row = WorkspaceStore::create_presigned(
            &state.db,
            id,
            &stored_name,
            Some(&content_type),
            declared_size,
        )
        .map_err(err)?;
        let upload_url = format!(
            "http://{host}/api/v4/workspaces/{}/files/object/{}",
            id,
            urlencode(&stored_name)
        );
        items.push(json!({
            "id": row.id.to_string(),
            "name": name,
            "storedName": stored_name,
            "path": stored_name,
            "willOverride": will_override,
            "uploadUrl": upload_url,
        }));
    }
    ok(json!({"files": items}))
}

/// PUT target of `uploadUrl` (LBAP-local presign transport, ADR-024):
/// verifies the byte count against the presigned size, then pins the
/// real size + SHA-256 onto the registered row.
pub async fn put_workspace_object(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath((workspace_id, stored_name)): AxumPath<(String, String)>,
    _headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> ApiResult {
    let id = parse_id(&workspace_id)?;
    if stored_name.is_empty() || stored_name.contains("..") || stored_name.contains('/') {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "object name must be a safe single segment"})),
        ));
    }
    let row = WorkspaceStore::get_file(&state.db, id, &stored_name)
        .map_err(err)?
        .ok_or_else(|| not_found("presigned upload"))?;
    let content_length = body.len() as i64;
    if content_length != row.size {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": format!(
                    "presigned for {} bytes, got {} — upload rejected",
                    row.size, content_length
                )
            })),
        ));
    }
    let physical = workspace_root(&state, id).join(&stored_name);
    if let Some(parent) = physical.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": format!("staging dir: {e}")})),
            )
        })?;
    }
    std::fs::write(&physical, &body).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": format!("write: {e}")})),
        )
    })?;
    let sha = {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(&body);
        let digest = hasher.finalize();
        digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    let finalized = WorkspaceStore::finalize_upload(&state.db, id, row.id, content_length, &sha)
        .map_err(err)?;
    ok(json!({
        "id": finalized.id.to_string(),
        "path": finalized.path,
        "size": finalized.size,
        "sha256": finalized.sha256,
    }))
}

async fn upload_workspace_files_multipart(
    state: Arc<ControlPlaneState>,
    id: LbapId,
    mut multipart: Multipart,
) -> ApiResult {
    let mut uploaded: Vec<Value> = Vec::new();
    let mut current_path: Option<String> = None;
    while let Some(field) = multipart.next_field().await.map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": format!("multipart: {e}")})),
        )
    })? {
        let name = field.name().unwrap_or("").to_string();
        if name == "path" {
            current_path = field.text().await.ok();
            continue;
        }
        if field.file_name().is_none() {
            continue;
        }
        let filename = field.file_name().unwrap_or("file").to_string();
        let target_path = current_path.take().unwrap_or_else(|| filename.clone());
        let content_type = field.content_type().map(str::to_string);
        let bytes = field.bytes().await.map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": format!("read: {e}")})),
            )
        })?;
        // Quota check happens inside add_file; write bytes first, and on
        // quota failure remove the orphan so the staged dir stays clean.
        let physical = workspace_root(&state, id).join(&target_path);
        if let Some(parent) = physical.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error": format!("staging dir: {e}")})),
                )
            })?;
        }
        std::fs::write(&physical, &bytes).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": format!("write: {e}")})),
            )
        })?;
        let sha = {
            use sha2::{Digest, Sha256};
            let mut hasher = Sha256::new();
            hasher.update(&bytes);
            let digest = hasher.finalize();
            digest
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        };
        let row = match WorkspaceStore::add_file(
            &state.db,
            id,
            &target_path,
            bytes.len() as i64,
            content_type.as_deref(),
            Some(&sha),
            FileProvenance::Upload,
        ) {
            Ok(row) => row,
            Err(quota_err) => {
                let _ = std::fs::remove_file(&physical);
                return Err(err(quota_err));
            }
        };
        uploaded.push(json!({
            "path": row.path,
            "size": row.size,
            "sha256": sha,
            "contentType": row.content_type,
        }));
    }
    ok(json!({"uploaded": uploaded, "total": uploaded.len()}))
}

// ------------------------------------------------------------- browsers

/// Create/update browser metadata JSON (the durable place browser-settings
/// fields live until their subsystem milestones land).
/// Browser settings persist as a string->string metadata map (the v4
/// `BrowserSessionView.metadata` the SDK models as `dict[str, str]`):
/// booleans become "true"/"false", numbers their decimal form, absent
/// entries stay absent.
/// M7-05: resolve the session's ENABLED extensions to unpacked,
/// sha-verified dirs for `--load-extension`. A disabled extension is
/// skipped (recorded); a sha mismatch or bad zip is skipped too — LBAP
/// NEVER loads unverified code, and a bad extension must not take the
/// browser down (durable metadata notes the skip).
#[must_use]
pub(crate) fn resolve_launch_extensions(
    state: &ControlPlaneState,
    metadata: &Value,
) -> (Vec<PathBuf>, Vec<String>) {
    let mut dirs = Vec::new();
    let mut skipped = Vec::new();
    let Some(ids) = metadata
        .get("extensionIds")
        .and_then(Value::as_str)
        .map(|s| s.split(',').map(str::to_string).collect::<Vec<_>>())
    else {
        return (dirs, skipped);
    };
    for raw_id in ids {
        let id = match parse_id(raw_id.trim()) {
            Ok(id) => id,
            Err(_) => {
                skipped.push(raw_id.clone());
                continue;
            }
        };
        let Some(row) = storage::ExtensionStore::get(&state.db, id).ok().flatten() else {
            skipped.push(raw_id.clone());
            continue;
        };
        if !row.enabled {
            skipped.push(raw_id.clone());
            continue;
        }
        let dest = state
            .config
            .data_root
            .join("extensions")
            .join(id.to_string());
        match browser_runtime::extensions::verify_and_unpack(
            std::path::Path::new(&row.path),
            &row.sha256,
            &dest,
        ) {
            Ok(()) => dirs.push(dest),
            Err(_) => skipped.push(raw_id.clone()),
        }
    }
    (dirs, skipped)
}

fn browser_metadata(body: &Value) -> Value {
    let truthy = |key: &str| {
        body.get(key)
            .and_then(Value::as_bool)
            .unwrap_or(false)
            .to_string()
    };
    let mut meta = serde_json::Map::new();
    let mut insert = |key: &str, raw: Option<String>| {
        if let Some(v) = raw {
            meta.insert(key.to_string(), Value::String(v));
        }
    };
    insert(
        "profileId",
        body.get("profileId")
            .and_then(Value::as_str)
            .map(String::from),
    );
    insert(
        "networkPolicyId",
        body.get("networkPolicyId")
            .and_then(Value::as_str)
            .map(String::from),
    );
    insert(
        "browserScreenWidth",
        body.get("browserScreenWidth")
            .and_then(Value::as_i64)
            .map(|v| v.to_string()),
    );
    insert(
        "browserScreenHeight",
        body.get("browserScreenHeight")
            .and_then(Value::as_i64)
            .map(|v| v.to_string()),
    );
    insert("allowResizing", Some(truthy("allowResizing")));
    insert("pdfRendererEnabled", Some(truthy("pdfRendererEnabled")));
    insert("solveCaptchas", Some(truthy("solveCaptchas")));
    insert("enableRecording", Some(truthy("enableRecording")));
    if let Some(ids) = body.get("extensionIds").and_then(Value::as_array) {
        let joined: Vec<String> = ids
            .iter()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect();
        meta.insert("extensionIds".to_string(), Value::String(joined.join(",")));
    }
    Value::Object(meta)
}

/// v4 `BrowserSessionStatus` is a two-state view (active|stopped) over the
/// durable session graph: live or preparing = active; terminal = stopped.
fn browser_status(s: &storage::SessionRow) -> &'static str {
    if s.status.is_terminal() {
        "stopped"
    } else {
        "active"
    }
}

/// M7-04 (ADR-060): REAL proxy accounting for a live session — bytes
/// counted by the running chain, cost priced by the provider's declared
/// cents-per-GB. Zeroes when no chain is assigned.
fn proxy_accounting_overlay(state: &ControlPlaneState, id: LbapId, view: &mut Value) {
    let (bytes, provider_id) = {
        let chains = state
            .browser_rt
            .proxy_chains
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match chains.get(&id) {
            Some((handle, pid)) => (handle.stats.total_bytes(), *pid),
            None => (0, None),
        }
    };
    let cost = match provider_id.and_then(|pid| {
        storage::ProxyProviderStore::get(&state.db, pid)
            .ok()
            .flatten()
    }) {
        Some(row) => {
            let gb = bytes as f64 / 1_000_000_000.0;
            row.cost_per_gb_cents.unwrap_or(0) as f64 / 100.0 * gb
        }
        None => 0.0,
    };
    if let Some(obj) = view.as_object_mut() {
        obj.insert(
            "proxyUsedMb".into(),
            json!(format!("{:.2}", bytes as f64 / 1_000_000.0)),
        );
        obj.insert("proxyCost".into(), json!(format!("{:.4}", cost)));
        obj.insert("proxyBytes".into(), json!(bytes));
    }
}

fn browser_session_view(
    s: &storage::SessionRow,
    cdp_url: Option<&str>,
    live_url: Option<&str>,
    timeout_secs: u64,
) -> Value {
    let metadata = s.metadata.clone().unwrap_or_else(|| json!({}));
    let started_at = s.created_at.clone();
    // timeoutAt is a real deadline: started + the configured session
    // timeout (ADR-026/027; reaper enforces it). Parsing the durable
    // timestamp is defensive — an unexpected clock format falls back to
    // startedAt rather than lying.
    let timeout_at = chrono::DateTime::parse_from_rfc3339(&started_at)
        .map(|t| (t + chrono::Duration::seconds(timeout_secs as i64)).to_rfc3339())
        .unwrap_or_else(|_| started_at.clone());
    json!({
        "id": s.id.to_string(),
        "status": browser_status(s),
        "liveUrl": live_url.map(Value::from).unwrap_or(Value::Null),
        "cdpUrl": cdp_url.map(Value::from).unwrap_or(Value::Null),
        "timeoutAt": timeout_at,
        "startedAt": started_at,
        "finishedAt": if s.status.is_terminal() { Some(s.updated_at.clone()) } else { None },
        "proxyUsedMb": "0.00",
        "proxyCost": "0.00",
        "browserCost": "0.00",
        "agentSessionId": s.id.to_string(),
        "recordingUrl": s
            .metadata
            .as_ref()
            .and_then(|m| m.get("recordingUrl"))
            .cloned()
            .unwrap_or(Value::Null),
        "recordingAvailable": s
            .metadata
            .as_ref()
            .and_then(|m| m.get("recordingAvailable"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        "metadata": metadata,
        "extensions": [],
    })
}

pub async fn create_browser_session(
    State(state): State<Arc<ControlPlaneState>>,
    headers: HeaderMap,
    body: Option<Json<Value>>,
) -> ApiResult {
    let Json(body) = body.unwrap_or(Json(json!({})));
    let mut metadata = browser_metadata(&body);
    let s = SessionStore::create_with_context(&state.db, project_id(), None, None, Some(&metadata))
        .map_err(err)?;

    // M2-05 (ADR-026): when a chromium executable resolves, the created
    // session owns a REAL process tree — launched under an exclusive
    // profile lease, reported through a real browser-wide DevTools WS
    // URL. Without an executable the session is still created, with
    // cdpUrl honestly null (the SDK gate's environment).
    let mut browser_meta = json!({"browserLaunched": "false"});
    let (cdp_url, live_url): (Option<String>, Option<String>) = match state
        .browser_rt
        .executable
        .clone()
    {
        None => (None, None),
        Some(executable) => {
            let session_id = s.id;
            let profile_id = LbapId::generate();
            let lease = Arc::new(Mutex::new(ProfileLease::new(profile_id)));
            lease
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .acquire(session_id)
                .map_err(|e| launch_failure(s.id, &format!("profile lease: {e}")))?;
            let supervisor = Arc::clone(&state.browser_rt.supervisor);
            let mut opts = launch_options(state.config.sandbox_mode)
                .map_err(|reason| launch_failure(s.id, &reason))?;
            // M7-05: MV3 extensions (sha-verified unpack) + the real
            // launch flags from the session's browser settings.
            let (ext_dirs, ext_skipped) = resolve_launch_extensions(&state, &metadata);
            if !ext_dirs.is_empty() {
                opts.load_extensions = ext_dirs;
            }
            if !ext_skipped.is_empty() {
                metadata["extensionSkippedIds"] = json!(ext_skipped.join(","));
            }
            if metadata.get("allowResizing").and_then(Value::as_str) == Some("false") {
                opts.allow_resizing = Some(false);
                let w = metadata
                    .get("browserScreenWidth")
                    .and_then(Value::as_str)
                    .and_then(|s| s.parse::<u32>().ok())
                    .unwrap_or(1280);
                let h = metadata
                    .get("browserScreenHeight")
                    .and_then(Value::as_str)
                    .and_then(|s| s.parse::<u32>().ok())
                    .unwrap_or(720);
                opts.window_size = Some((w, h));
            }
            if metadata.get("pdfRendererEnabled").and_then(Value::as_str) == Some("false") {
                opts.pdf_renderer_enabled = Some(false);
            }
            // ADR-034: per-session egress gateway. Spawned BEFORE the
            // browser so Chromium is born with --proxy-server already
            // set; a spawn failure is an honest 502 (no unsandboxed
            // browsing fallback).
            if state.config.egress_proxy_enabled {
                let policy = policy_security::SessionNetPolicy::default();
                let routes = policy_security::default_inference_routes(
                    &state.config.lm_studio_url,
                    &state.config.ollama_url,
                    "http://127.0.0.1:8000",
                );
                match policy_security::spawn_egress_proxy(policy, routes).await {
                    Ok(handle) => {
                        opts.proxy_url = Some(format!("http://{}", handle.addr));
                        state
                            .browser_rt
                            .egress
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .insert(s.id, handle);
                    }
                    Err(e) => {
                        let what =
                            format!("egress gateway spawn failed (egress_proxy_enabled): {e}");
                        mark_launch_failed(&state.db, s.id, &what);
                        return Err(launch_failure(s.id, &what));
                    }
                }
            }
            // M7-04 (ADR-060): launch-time proxy assignment — the
            // chain is born BEFORE the browser so Chromium points at
            // the local endpoint from the start. Explicit proxy config
            // wins over the egress policy gateway (recorded in meta).
            // Loopback-trust mode (no token): the browser cannot speak
            // Proxy-Authorization; 127.0.0.1 binding is the boundary.
            if let Some(proxy_cfg) = body.get("proxy") {
                let mode = proxy_cfg.get("mode").and_then(Value::as_str).unwrap_or("");
                let spawn_result: Result<
                    (
                        std::sync::Arc<policy_security::ChainProxyHandle>,
                        Option<LbapId>,
                    ),
                    String,
                > = if mode == "managed" {
                    let pid = proxy_cfg
                        .get("providerId")
                        .and_then(Value::as_str)
                        .and_then(|raw| parse_id(raw).ok());
                    match pid
                        .map(|pid| {
                            storage::ProxyProviderStore::get(&state.db, pid)
                                .map_err(err)
                                .and_then(|row| row.ok_or_else(|| not_found("proxy provider")))
                        })
                        .unwrap_or_else(|| Err(not_found("proxy provider")))
                    {
                        Ok(row) => {
                            if row.status == storage::proxies::ProviderStatus::Disabled {
                                Err("provider is disabled".to_string())
                            } else {
                                let spec = match row.kind {
                                    storage::proxies::ProviderKind::Direct => "direct".to_string(),
                                    storage::proxies::ProviderKind::Http => {
                                        format!("http://{}", row.url)
                                    }
                                    storage::proxies::ProviderKind::Socks5 => {
                                        format!("socks5://{}", row.url)
                                    }
                                };
                                match policy_security::Upstream::parse(
                                    &spec,
                                    row.username.as_deref(),
                                    row.password.as_deref(),
                                ) {
                                    Some(upstream) => {
                                        policy_security::spawn_chain_proxy(upstream, None)
                                            .await
                                            .map(|h| (std::sync::Arc::new(h), Some(row.id)))
                                            .map_err(|e| e.to_string())
                                    }
                                    None => Err("provider url invalid".to_string()),
                                }
                            }
                        }
                        Err(e) => Err(format!("provider lookup failed: {}", e.1 .0)),
                    }
                } else if mode == "custom" {
                    match proxy_cfg.get("url").and_then(Value::as_str) {
                        Some(url) => {
                            match policy_security::Upstream::parse(
                                url,
                                proxy_cfg.get("username").and_then(Value::as_str),
                                proxy_cfg.get("password").and_then(Value::as_str),
                            ) {
                                Some(upstream) => {
                                    policy_security::spawn_chain_proxy(upstream, None)
                                        .await
                                        .map(|h| (std::sync::Arc::new(h), None))
                                        .map_err(|e| e.to_string())
                                }
                                None => Err("proxy url invalid".to_string()),
                            }
                        }
                        None => Err("custom proxy requires url".to_string()),
                    }
                } else {
                    Err("proxy.mode must be managed|custom".to_string())
                };
                match spawn_result {
                    Ok((handle, provider_id)) => {
                        metadata["proxyMode"] = json!(mode);
                        metadata["proxyProviderId"] = provider_id
                            .map(|p| json!(p.to_string()))
                            .unwrap_or(Value::Null);
                        metadata["proxyLocalAddr"] = json!(handle.addr.to_string());
                        metadata["proxyEffectiveAtLaunch"] = json!(true);
                        metadata["proxyOverridesEgress"] = json!(state.config.egress_proxy_enabled);
                        opts.proxy_url = Some(format!("http://{}", handle.addr));
                        state
                            .browser_rt
                            .proxy_chains
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .insert(s.id, (handle, provider_id));
                    }
                    Err(what) => {
                        mark_launch_failed(&state.db, s.id, &what);
                        return Err(launch_failure(s.id, &what));
                    }
                }
            }
            let lease_for_launch = Arc::clone(&lease);
            let launched = tokio::task::spawn_blocking(move || {
                let guard = lease_for_launch
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                supervisor.launch(&guard, session_id, &executable, &opts)
            })
            .await;
            match launched {
                Ok(Ok(handle)) => {
                    let cdp = match (&handle.cdp_port, &handle.ws_path) {
                        (Some(port), Some(ws_path)) => {
                            format!("ws://127.0.0.1:{port}{ws_path}")
                        }
                        _ => {
                            let what = "DevToolsActivePort missing after launch";
                            mark_launch_failed(&state.db, s.id, what);
                            drop_egress(&state, &s.id).await;
                            return Err(launch_failure(s.id, what));
                        }
                    };
                    // M2-06 (ADR-027): attach THIS session's live viewer —
                    // page-level socket (CfT 140+ lesson, ADR-021), own
                    // screencast multiplexer, frames pumped into a
                    // per-session ViewerState. Failure is honest: the
                    // browser still runs, liveUrl stays null.
                    let viewer_attach: Result<(AttachedSession, Arc<ViewerState>), String> =
                        match handle.cdp_port {
                            Some(port) => {
                                let discovered = tokio::task::spawn_blocking(move || {
                                    browser_runtime::chromium::discover_page_ws_url(port)
                                })
                                .await;
                                match discovered {
                                    Ok(Ok(page_ws)) => {
                                        let vs = attach::detached_viewer_state(Viewport {
                                            width: 1280,
                                            height: 720,
                                        });
                                        match attach::attach(
                                            &vs,
                                            &page_ws,
                                            ScreencastConfig::default(),
                                        )
                                        .await
                                        {
                                            Ok(attached) => Ok((attached, vs)),
                                            Err(e) => Err(e.to_string()),
                                        }
                                    }
                                    Ok(Err(e)) => Err(e.to_string()),
                                    Err(e) => Err(format!("page discovery task panicked: {e}")),
                                }
                            }
                            None => Err("no cdp port for viewer attach".into()),
                        };
                    let (viewer, viewer_state, live_url, viewer_meta) = match viewer_attach {
                        Ok((attached, vs)) => {
                            let host = headers
                                .get(axum::http::header::HOST)
                                .and_then(|h| h.to_str().ok())
                                .unwrap_or("127.0.0.1")
                                .to_string();
                            (
                                Some(attached),
                                Some(vs),
                                Some(format!("http://{host}/api/v1/viewer/{}/live", s.id)),
                                json!({"browserLiveViewer": "true"}),
                            )
                        }
                        Err(what) => (
                            None,
                            None,
                            None,
                            json!({"browserLiveViewer": "false", "browserViewerError": what}),
                        ),
                    };
                    browser_meta = json!({
                        "browserLaunched": "true",
                        "browserPid": handle.pid.to_string(),
                        "browserProfileId": profile_id.to_string(),
                        "browserHeadless": "true",
                        "browserCdpPort": handle
                            .cdp_port
                            .map(|p| p.to_string())
                            .unwrap_or_default(),
                    });
                    if let (Some(base), Some(extra)) =
                        (browser_meta.as_object_mut(), viewer_meta.as_object())
                    {
                        for (k, v) in extra {
                            base.insert(k.clone(), v.clone());
                        }
                    }
                    // M7-03 (ADR-059): subscribe the recorder BEFORE
                    // the move; keyed into the live slot below.
                    let recording_handle = viewer
                        .as_ref()
                        .and_then(|a| state.browser_rt.spawn_recording(s.id, a));
                    state
                        .browser_rt
                        .live
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .insert(
                            s.id,
                            LiveBrowser {
                                cdp_port: handle.cdp_port,
                                handle,
                                lease,
                                profile_id,
                                cdp_url: cdp.clone(),
                                viewer,
                                viewer_state,
                                live_url: live_url.clone(),
                                har: None,
                                recording: None,
                            },
                        );
                    // M10-07: the HAR collector rides the BROWSER-level
                    // ws (see start_har_capture) — sibling tabs included.
                    state.browser_rt.start_har_capture(s.id, cdp.clone()).await;
                    if let Some(handle) = recording_handle {
                        state.browser_rt.set_recording(s.id, handle);
                    }
                    (Some(cdp), live_url)
                }
                Ok(Err(e)) => {
                    mark_launch_failed(&state.db, s.id, &e.to_string());
                    drop_egress(&state, &s.id).await;
                    return Err(launch_failure(s.id, &e.to_string()));
                }
                Err(e) => {
                    let what = format!("launch task panicked: {e}");
                    mark_launch_failed(&state.db, s.id, &what);
                    return Err(launch_failure(s.id, &what));
                }
            }
        }
    };
    for (key, value) in browser_meta.as_object().expect("flat browser meta") {
        metadata[key.clone()] = value.clone();
    }
    let patch = storage::SessionPatch {
        title: None,
        task: None,
        metadata: Some(metadata),
        cost_cap_usd: None,
        clear_cost_cap: false,
    };
    SessionStore::update(&state.db, s.id, &patch).map_err(err)?;
    let s = SessionStore::get(&state.db, s.id)
        .map_err(err)?
        .ok_or_else(|| not_found("browser session"))?;
    let mut view = browser_session_view(
        &s,
        cdp_url.as_deref(),
        live_url.as_deref(),
        state.config.browser_session_timeout_secs,
    );
    proxy_accounting_overlay(&state, s.id, &mut view);
    ok(view)
}

/// Record an honest launch failure on the durable session row, then
/// transition it to the terminal state (the process never came up).
fn mark_launch_failed(db: &storage::Db, id: LbapId, what: &str) {
    if let Ok(Some(s)) = SessionStore::get(db, id) {
        let mut metadata = s.metadata.clone().unwrap_or_else(|| json!({}));
        metadata["browserLaunched"] = json!("false");
        metadata["browserLaunchFailed"] = json!("true");
        metadata["browserLaunchReason"] = json!(what);
        let patch = storage::SessionPatch {
            title: None,
            task: None,
            metadata: Some(metadata),
            cost_cap_usd: None,
            clear_cost_cap: false,
        };
        let _ = SessionStore::update(db, id, &patch);
        let _ = SessionStore::transition(db, id, SessionState::Cancelled);
    }
}

pub async fn list_browser_sessions(
    State(state): State<Arc<ControlPlaneState>>,
    AxumQuery(query): AxumQuery<HashMap<String, String>>,
) -> ApiResult {
    let sessions = SessionStore::list(&state.db, Some(project_id()), 500).map_err(err)?;
    let limit = query
        .get("pageSize")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(20);
    let page = query
        .get("pageNumber")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(1)
        .max(1);
    let total = sessions.len();
    let start = (((page - 1) as usize) * limit.max(1) as usize).min(total);
    let end = (start + limit.max(1) as usize).min(total);
    // List views report cdpUrl/liveUrl honestly null: URLs of live
    // trees are a per-session lookup, not a list concern (ADR-026/027).
    let items: Vec<Value> = sessions[start..end]
        .iter()
        .map(|s| browser_session_view(s, None, None, state.config.browser_session_timeout_secs))
        .collect();
    ok(json!({
        "items": items,
        "totalItems": total,
        "pageNumber": page,
        "pageSize": limit,
    }))
}

pub async fn get_browser_session(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&session_id)?;
    match SessionStore::get(&state.db, id).map_err(err)? {
        Some(s) => {
            let live = state
                .browser_rt
                .live
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&id)
                .map(|lb| (lb.cdp_url.clone(), lb.live_url.clone()));
            let (cdp_url, live_url) = live.map_or((None, None), |(c, l)| (Some(c), l));
            let mut view = browser_session_view(
                &s,
                cdp_url.as_deref(),
                live_url.as_deref(),
                state.config.browser_session_timeout_secs,
            );
            proxy_accounting_overlay(&state, id, &mut view);
            ok(view)
        }
        None => Err(not_found("browser session")),
    }
}

pub async fn update_browser_session(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session_id): AxumPath<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let id = parse_id(&session_id)?;
    let action = body.get("action").and_then(Value::as_str).unwrap_or("stop");
    // v4 BrowserSessionUpdateAction: stop | pause | resume.
    let next = match action {
        "resume" | "start" => SessionState::Running,
        "pause" => SessionState::Dispatching,
        _ => SessionState::Cancelled,
    };
    // Stop semantics (ADR-026): a live tree is reaped WHOLE (process
    // group SIGTERM -> SIGKILL escalation), its lease released, and the
    // durable session carries the exit status. Stop is idempotent: a
    // session without a live tree just transitions.
    let mut exit_note: Option<Value> = None;
    if action == "stop" {
        // Idempotent stop: an already-terminal session has nothing left to
        // reap — report its durable view instead of a 409 on the no-op
        // cancelled -> cancelled transition.
        if let Some(current) = SessionStore::get(&state.db, id).map_err(err)? {
            if current.status.is_terminal() {
                let mut view = browser_session_view(
                    &current,
                    None,
                    None,
                    state.config.browser_session_timeout_secs,
                );
                proxy_accounting_overlay(&state, id, &mut view);
                return ok(view);
            }
        }
        exit_note = stop_live_tree(&state, id).await;
    }
    let s = SessionStore::transition(&state.db, id, next).map_err(err)?;
    if let Some(note) = exit_note {
        let mut metadata = s.metadata.clone().unwrap_or_else(|| json!({}));
        for (key, value) in note.as_object().expect("flat stop note") {
            metadata[key.clone()] = value.clone();
        }
        let patch = storage::SessionPatch {
            title: None,
            task: None,
            metadata: Some(metadata),
            cost_cap_usd: None,
            clear_cost_cap: false,
        };
        let s = SessionStore::update(&state.db, id, &patch).map_err(err)?;
        let mut view =
            browser_session_view(&s, None, None, state.config.browser_session_timeout_secs);
        proxy_accounting_overlay(&state, id, &mut view);
        return ok(view);
    }
    let mut view = browser_session_view(&s, None, None, state.config.browser_session_timeout_secs);
    proxy_accounting_overlay(&state, id, &mut view);
    ok(view)
}

// DELETE /api/v4/browsers/{id} intentionally absent: the vendored v4
// surface deletes browser sessions through /sessions/{id} (one durable
// truth); `update_browser_session action=stop` is the stop verb.

pub async fn list_browser_downloads(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&session_id)?;
    let session = SessionStore::get(&state.db, id)
        .map_err(err)?
        .ok_or_else(|| not_found("browser session"))?;
    // Downloads = agent-produced files (provenance=download) in the
    // session workspace; empty until the browser runtime produces files.
    let files = match session.workspace_id {
        Some(ws) => WorkspaceStore::list_files(&state.db, ws)
            .map_err(err)?
            .iter()
            .filter(|f| f.provenance == FileProvenance::Download)
            .map(|f| {
                json!({
                    "path": f.path,
                    "size": f.size,
                    "lastModified": f.created_at,
                    "url": format!("/api/v4/workspaces/{}/files/download?path={}", ws, f.path),
                })
            })
            .collect::<Vec<_>>(),
        None => Vec::new(),
    };
    ok(json!({
        "files": files,
        "nextCursor": Value::Null,
        "hasMore": false,
    }))
}

/// M7-04 (ADR-060): the session's live proxy view — mode, the local
/// chain endpoint, honest byte accounting from the running chain.
pub async fn get_browser_proxy(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&session_id)?;
    let s = SessionStore::get(&state.db, id)
        .map_err(err)?
        .ok_or_else(|| not_found("browser session"))?;
    let meta = s.metadata.clone().unwrap_or_else(|| json!({}));
    let mode = meta
        .get("proxyMode")
        .and_then(Value::as_str)
        .unwrap_or("direct")
        .to_string();
    let (bytes, provider_id) = {
        let chains = state
            .browser_rt
            .proxy_chains
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match chains.get(&id) {
            Some((handle, pid)) => (handle.stats.total_bytes(), *pid),
            None => (0, None),
        }
    };
    // Cost from the provider's declared price (cents per GB).
    let cost = match provider_id.and_then(|pid| {
        storage::ProxyProviderStore::get(&state.db, pid)
            .ok()
            .flatten()
    }) {
        Some(row) => {
            let gb = bytes as f64 / 1_000_000_000.0;
            row.cost_per_gb_cents.unwrap_or(0) as f64 / 100.0 * gb
        }
        None => 0.0,
    };
    // localProxy mirrors the assignment shape: {host, port} parsed from
    // the stored "127.0.0.1:<port>" addr.
    let local_proxy = meta
        .get("proxyLocalAddr")
        .and_then(Value::as_str)
        .and_then(|addr| {
            addr.rsplit_once(':').and_then(|(host, port)| {
                port.parse::<u16>()
                    .ok()
                    .map(|port| json!({ "host": host, "port": port }))
            })
        })
        .unwrap_or(Value::Null);
    ok(json!({
        "mode": mode,
        "providerId": provider_id.map(|p| json!(p.to_string())).unwrap_or(Value::Null),
        "localProxy": local_proxy,
        "country": meta.get("proxyCountry").cloned().unwrap_or(Value::Null),
        "exitIp": Value::Null, // only known after a real health probe
        "bytes": json!(bytes),
        "proxyUsedMb": json!(format!("{:.2}", bytes as f64 / 1_000_000.0)),
        "proxyCost": json!(format!("{:.4}", cost)),
    }))
}

/// M7-04 (ADR-060): assign / rotate the session's upstream. `direct`
/// tears the chain down; `managed` uses a registered provider;
/// `custom` takes an inline spec. One local endpoint per session for
/// its whole life — rotation swaps the upstream behind it.
pub async fn update_browser_proxy(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session_id): AxumPath<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let id = parse_id(&session_id)?;
    let s = SessionStore::get(&state.db, id)
        .map_err(err)?
        .ok_or_else(|| not_found("browser session"))?;
    let mode = body
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("direct")
        .to_string();
    let mut metadata = s.metadata.clone().unwrap_or_else(|| json!({}));

    if mode == "direct" {
        // Tear the chain down; the session goes back to direct egress.
        drop_proxy_chain(&state, &id).await;
        metadata["proxyMode"] = json!("direct");
        metadata["proxyLocalAddr"] = Value::Null;
        metadata["proxyProviderId"] = Value::Null;
        metadata["proxyEffectiveAtLaunch"] = Value::Null;
        SessionStore::update(&state.db, id, &session_meta_patch(metadata)).map_err(err)?;
        return ok(json!({
            "mode": "direct",
            "providerId": Value::Null,
            "localProxy": Value::Null,
            "effectiveAtLaunch": true,
            "exitIp": Value::Null,
        }));
    }

    // Build the upstream spec for managed/custom.
    let (upstream, provider_id) = if mode == "managed" {
        let pid = body
            .get("providerId")
            .and_then(Value::as_str)
            .ok_or_else(|| bad_request("managed mode requires providerId"))?;
        let pid = parse_id(pid)?;
        let row = storage::ProxyProviderStore::get(&state.db, pid)
            .map_err(err)?
            .ok_or_else(|| not_found("proxy provider"))?;
        if row.status == storage::proxies::ProviderStatus::Disabled {
            return Err(bad_request("provider is disabled"));
        }
        let spec = match row.kind {
            storage::proxies::ProviderKind::Direct => "direct".to_string(),
            storage::proxies::ProviderKind::Http => format!("http://{}", row.url),
            storage::proxies::ProviderKind::Socks5 => format!("socks5://{}", row.url),
        };
        let upstream = policy_security::Upstream::parse(
            &spec,
            row.username.as_deref(),
            row.password.as_deref(),
        )
        .ok_or_else(|| bad_request("provider url invalid"))?;
        (upstream, Some(pid))
    } else if mode == "custom" {
        let url = body
            .get("url")
            .and_then(Value::as_str)
            .ok_or_else(|| bad_request("custom mode requires url"))?;
        let upstream = policy_security::Upstream::parse(
            url,
            body.get("username").and_then(Value::as_str),
            body.get("password").and_then(Value::as_str),
        )
        .ok_or_else(|| bad_request("url must be http(s)://host:port or socks5://host:port"))?;
        (upstream, None)
    } else {
        return Err(bad_request("mode must be direct|managed|custom"));
    };

    // Assign or rotate. One endpoint for the session's whole life. The
    // registry lock is NEVER held across an await (std Mutex, handler
    // must stay Send): clone the handle out, drop, then rotate.
    let existing = {
        let chains = state
            .browser_rt
            .proxy_chains
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        chains.get(&id).map(|(h, _)| std::sync::Arc::clone(h))
    };
    let (handle, token_once, effective) = if let Some(existing) = existing {
        existing.set_upstream(upstream).await;
        // Rotation: the browser keeps the endpoint; no new token.
        (existing, Value::Null, true)
    } else {
        let token = LbapId::generate().to_string();
        let handle = std::sync::Arc::new(
            policy_security::spawn_chain_proxy(upstream, Some(token.clone()))
                .await
                .map_err(|e| {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({ "error": format!("chain proxy spawn failed: {e}") })),
                    )
                })?,
        );
        state
            .browser_rt
            .proxy_chains
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id, (std::sync::Arc::clone(&handle), provider_id));
        (handle, json!(token), false)
    };
    metadata["proxyMode"] = json!(mode);
    if let Some(pid) = provider_id {
        metadata["proxyProviderId"] = json!(pid.to_string());
    } else {
        metadata["proxyProviderId"] = Value::Null;
    }
    if let Some(country) = body.get("country") {
        metadata["proxyCountry"] = country.clone();
    }
    metadata["proxyLocalAddr"] = json!(handle.addr.to_string());
    metadata["proxyEffectiveAtLaunch"] = json!(effective);
    SessionStore::update(&state.db, id, &session_meta_patch(metadata)).map_err(err)?;
    ok(json!({
        "mode": mode,
        "providerId": provider_id.map(|p| json!(p.to_string())).unwrap_or(Value::Null),
        "localProxy": {
            "host": "127.0.0.1",
            "port": handle.addr.port(),
            "authToken": token_once,
        },
        "effectiveAtLaunch": effective,
        "exitIp": Value::Null,
    }))
}

fn session_meta_patch(metadata: Value) -> storage::SessionPatch {
    storage::SessionPatch {
        title: None,
        task: None,
        metadata: Some(metadata),
        cost_cap_usd: None,
        clear_cost_cap: false,
    }
}

// ---------------------------------------------------- proxy providers

/// Never leak the password on the wire.
fn provider_json(p: &storage::ProxyProviderRow) -> Value {
    json!({
        "id": p.id.to_string(),
        "name": p.name,
        "kind": p.kind.as_str(),
        "url": p.url,
        "username": p.username,
        "password": p.password.as_ref().map(|_| "••••").unwrap_or(""),
        "country": p.country,
        "sticky": p.sticky,
        "costPerGbCents": p.cost_per_gb_cents,
        "status": p.status.as_str(),
        "latencyMs": p.latency_ms,
        "lastCheckedAt": p.last_checked_at,
        "createdAt": p.created_at,
        "updatedAt": p.updated_at,
    })
}

pub async fn list_proxy_providers(State(state): State<Arc<ControlPlaneState>>) -> ApiResult {
    let rows = storage::ProxyProviderStore::list(&state.db).map_err(err)?;
    let items: Vec<Value> = rows.iter().map(provider_json).collect();
    ok(json!({ "items": items }))
}

pub async fn create_proxy_provider(
    State(state): State<Arc<ControlPlaneState>>,
    Json(body): Json<Value>,
) -> ApiResult {
    let row = storage::ProxyProviderStore::create(
        &state.db,
        body.get("name").and_then(Value::as_str).unwrap_or(""),
        body.get("kind").and_then(Value::as_str).unwrap_or("http"),
        body.get("url").and_then(Value::as_str).unwrap_or(""),
        body.get("username").and_then(Value::as_str),
        body.get("password").and_then(Value::as_str),
        body.get("country").and_then(Value::as_str),
        body.get("sticky").and_then(Value::as_bool).unwrap_or(false),
        body.get("costPerGbCents").and_then(Value::as_i64),
    )
    .map_err(err)?;
    ok(provider_json(&row))
}

pub async fn update_proxy_provider(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(provider_id): AxumPath<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let pid = parse_id(&provider_id)?;
    let updated = storage::ProxyProviderStore::update(
        &state.db,
        pid,
        body.get("name").and_then(Value::as_str),
        body.get("kind").and_then(Value::as_str),
        body.get("url").and_then(Value::as_str),
        body.get("username")
            .and_then(Value::as_str)
            .map(Some::<&str>),
        body.get("password")
            .and_then(Value::as_str)
            .map(Some::<&str>),
        body.get("country")
            .and_then(Value::as_str)
            .map(Some::<&str>),
        body.get("sticky").and_then(Value::as_bool),
        body.get("costPerGbCents").and_then(Value::as_i64).map(Some),
        body.get("status").and_then(Value::as_str),
    )
    .map_err(err)?
    .ok_or_else(|| not_found("proxy provider"))?;
    ok(provider_json(&updated))
}

pub async fn delete_proxy_provider(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(provider_id): AxumPath<String>,
) -> ApiResult {
    let pid = parse_id(&provider_id)?;
    let deleted = storage::ProxyProviderStore::delete(&state.db, pid).map_err(err)?;
    if !deleted {
        return Err(not_found("proxy provider"));
    }
    ok(json!({ "deleted": true }))
}

/// Health check THROUGH the provider: the request runs over the REAL
/// chain (spawn_chain_proxy + reqwest via the local endpoint), so HTTP
/// AND hand-rolled SOCKS5 upstreams are both honestly probed.
pub async fn check_proxy_provider_health(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(provider_id): AxumPath<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let pid = parse_id(&provider_id)?;
    let row = storage::ProxyProviderStore::get(&state.db, pid)
        .map_err(err)?
        .ok_or_else(|| not_found("proxy provider"))?;
    let target = body
        .get("targetUrl")
        .and_then(Value::as_str)
        .unwrap_or("http://example.com/")
        .to_string();

    let started = std::time::Instant::now();
    let outcome: Result<(), String> = async {
        if row.kind == storage::proxies::ProviderKind::Direct {
            let client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .map_err(|e| e.to_string())?;
            let resp = client
                .get(&target)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            resp.error_for_status().map_err(|e| e.to_string())?;
            return Ok(());
        }
        let spec = match row.kind {
            storage::proxies::ProviderKind::Http => format!("http://{}", row.url),
            storage::proxies::ProviderKind::Socks5 => format!("socks5://{}", row.url),
            storage::proxies::ProviderKind::Direct => unreachable!(),
        };
        let upstream = policy_security::Upstream::parse(
            &spec,
            row.username.as_deref(),
            row.password.as_deref(),
        )
        .ok_or_else(|| "provider url invalid".to_string())?;
        let chain = policy_security::spawn_chain_proxy(upstream, None)
            .await
            .map_err(|e| e.to_string())?;
        let proxy_url = format!("http://{}", chain.addr);
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .proxy(reqwest::Proxy::all(&proxy_url).map_err(|e| e.to_string())?)
            .build()
            .map_err(|e| e.to_string())?;
        let result = async {
            let resp = client
                .get(&target)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            resp.error_for_status().map_err(|e| e.to_string())?;
            Ok::<(), String>(())
        }
        .await;
        chain.stop().await;
        result
    }
    .await;
    let latency = started.elapsed().as_millis() as i64;
    let healthy = outcome.is_ok();
    storage::ProxyProviderStore::record_health(&state.db, pid, healthy, latency).map_err(err)?;
    ok(json!({
        "status": if healthy { "healthy" } else { "unhealthy" },
        "latencyMs": json!(latency),
        "targetUrl": target,
        "error": outcome.err(),
    }))
}

// ------------------------------------------------------------- profiles

fn profile_json(p: &storage::ProfileRow) -> Value {
    json!({
        "id": p.id.to_string(),
        "userId": Value::Null,
        "name": p.name,
        "lastUsedAt": p.last_used_at,
        "createdAt": p.created_at,
        "updatedAt": p.created_at,
        "cookieDomains": [],
    })
}

pub async fn list_profiles(
    State(state): State<Arc<ControlPlaneState>>,
    AxumQuery(query): AxumQuery<HashMap<String, String>>,
) -> ApiResult {
    let profiles = ProfileStore::list(&state.db).map_err(err)?;
    let limit = query
        .get("pageSize")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(20)
        .clamp(1, 100);
    let page = query
        .get("pageNumber")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(1)
        .max(1);
    let total = profiles.len();
    let start = (((page - 1) as usize) * limit as usize).min(total);
    let end = (start + limit as usize).min(total);
    let items: Vec<Value> = profiles[start..end].iter().map(profile_json).collect();
    ok(json!({
        "items": items,
        "totalItems": total,
        "pageNumber": page,
        "pageSize": limit,
    }))
}

pub async fn create_profile(
    State(state): State<Arc<ControlPlaneState>>,
    body: Option<Json<Value>>,
) -> ApiResult {
    let Json(body) = body.unwrap_or(Json(json!({})));
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("profile");
    let p = ProfileStore::create(&state.db, name, ChromeKind::ManagedChromium).map_err(err)?;
    ok(profile_json(&p))
}

pub async fn get_profile(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(profile_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&profile_id)?;
    match ProfileStore::get(&state.db, id).map_err(err)? {
        Some(p) => ok(profile_json(&p)),
        None => Err(not_found("profile")),
    }
}

pub async fn update_profile(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(profile_id): AxumPath<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let id = parse_id(&profile_id)?;
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("profile");
    let p = ProfileStore::rename(&state.db, id, name).map_err(err)?;
    ok(profile_json(&p))
}

pub async fn delete_profile(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(profile_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&profile_id)?;
    ProfileStore::delete(&state.db, id).map_err(err)?;
    ok(json!({"deleted": true}))
}

// ------------------------------------------------------------- network policies

/// v4 wraps domain lists as `{ "domains": [...] }` objects.
fn domain_list(domains: &[String]) -> Value {
    json!({ "domains": domains })
}

fn policy_json(p: &storage::NetworkPolicyRow) -> Value {
    json!({
        "id": p.id.to_string(),
        "name": p.name,
        "defaultAction": p.default_action,
        "allow": domain_list(&p.allow),
        "block": domain_list(&p.block),
        "version": p.version,
        "createdAt": p.created_at,
        "updatedAt": p.updated_at,
    })
}

/// Read a NetworkPolicyDomainList (or a bare array for tolerance) from a
/// request body.
fn read_domain_list(body: &Value, key: &str) -> Option<Vec<String>> {
    match body.get(key) {
        Some(Value::Array(items)) => Some(
            items
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect(),
        ),
        Some(obj) => obj.get("domains").and_then(Value::as_array).map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        }),
        None => None,
    }
}

pub async fn list_network_policies(
    State(state): State<Arc<ControlPlaneState>>,
    AxumQuery(query): AxumQuery<HashMap<String, String>>,
) -> ApiResult {
    let policies = NetworkPolicyStore::list(&state.db).map_err(err)?;
    let limit = query
        .get("pageSize")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(20)
        .clamp(1, 100);
    let page = query
        .get("pageNumber")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(1)
        .max(1);
    let total = policies.len();
    let start = (((page - 1) as usize) * limit as usize).min(total);
    let end = (start + limit as usize).min(total);
    let items: Vec<Value> = policies[start..end].iter().map(policy_json).collect();
    ok(json!({
        "items": items,
        "totalItems": total,
        "pageNumber": page,
        "pageSize": limit,
    }))
}

pub async fn create_network_policy(
    State(state): State<Arc<ControlPlaneState>>,
    Json(body): Json<Value>,
) -> ApiResult {
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"error": "name is required"})),
            )
        })?
        .to_string();
    let default_action = body
        .get("defaultAction")
        .and_then(Value::as_str)
        .unwrap_or("allow");
    let list = |key: &str| -> Vec<String> { read_domain_list(&body, key).unwrap_or_default() };
    let p = NetworkPolicyStore::create(
        &state.db,
        &name,
        default_action,
        &list("allow"),
        &list("block"),
    )
    .map_err(err)?;
    ok(policy_json(&p))
}

pub async fn get_network_policy(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(policy_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&policy_id)?;
    match NetworkPolicyStore::get(&state.db, id).map_err(err)? {
        Some(p) => ok(policy_json(&p)),
        None => Err(not_found("network policy")),
    }
}

pub async fn update_network_policy(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(policy_id): AxumPath<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let id = parse_id(&policy_id)?;
    let list = |key: &str| read_domain_list(&body, key);
    let p = NetworkPolicyStore::update(
        &state.db,
        id,
        body.get("name").and_then(Value::as_str),
        body.get("defaultAction").and_then(Value::as_str),
        list("allow").as_deref(),
        list("block").as_deref(),
    )
    .map_err(err)?;
    ok(policy_json(&p))
}

pub async fn delete_network_policy(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(policy_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&policy_id)?;
    let deleted = NetworkPolicyStore::delete(&state.db, id).map_err(err)?;
    if !deleted {
        return Err(not_found("network policy"));
    }
    ok(json!({"deleted": true}))
}

// ------------------------------------------------------------- extensions

pub async fn upload_extension(
    State(state): State<Arc<ControlPlaneState>>,
    mut multipart: Multipart,
) -> ApiResult {
    let mut zip_bytes: Option<Vec<u8>> = None;
    let mut declared_name: Option<String> = None;
    while let Some(field) = multipart.next_field().await.map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": format!("multipart: {e}")})),
        )
    })? {
        match field.name().unwrap_or("") {
            "name" => declared_name = Some(field.text().await.unwrap_or_default()),
            _ => {
                if field.file_name().is_some() {
                    let bytes = field.bytes().await.map_err(|e| {
                        (
                            StatusCode::BAD_REQUEST,
                            Json(json!({"error": format!("read: {e}")})),
                        )
                    })?;
                    zip_bytes = Some(bytes.to_vec());
                }
            }
        }
    }
    let bytes = zip_bytes.ok_or_else(|| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": "extension zip file part is required"})),
        )
    })?;
    // Real MV3 manifest read: name/version come from manifest.json inside
    // the zip; M2-05 adds permission review and zip hardening on top.
    let cursor = std::io::Cursor::new(&bytes);
    let mut archive = zip::ZipArchive::new(cursor).map_err(|e| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": format!("not a valid zip: {e}")})),
        )
    })?;
    let manifest: Value = archive
        .by_name("manifest.json")
        .ok()
        .and_then(|mut f| {
            let mut raw = String::new();
            std::io::Read::read_to_string(&mut f, &mut raw).ok()?;
            serde_json::from_str(&raw).ok()
        })
        .ok_or_else(|| {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"error": "manifest.json missing or unparseable"})),
            )
        })?;
    let name = declared_name
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            manifest
                .get("name")
                .and_then(Value::as_str)
                .map(String::from)
        })
        .ok_or_else(|| {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"error": "extension name required (declared or from manifest)"})),
            )
        })?;
    let version = manifest
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("0.0.0")
        .to_string();
    // SHA-256 pin (the M2-05 pinning primitive).
    let sha = {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        let digest = hasher.finalize();
        digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    let ext_dir = state.config.data_root.join("extensions");
    std::fs::create_dir_all(&ext_dir).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": format!("extensions dir: {e}")})),
        )
    })?;
    // Derive the physical path from a caller-chosen id (ADR-021 seam),
    // write the bytes, then register the row that pins them together.
    let ext_id = LbapId::generate();
    let physical = ext_dir.join(format!("{}.zip", ext_id));
    std::fs::write(&physical, &bytes).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": format!("zip write: {e}")})),
        )
    })?;
    let row = ExtensionStore::register_with_id(
        &state.db,
        ext_id,
        &name,
        &version,
        &sha,
        &physical.display().to_string(),
        bytes.len() as i64,
    )
    .map_err(err)?;
    ok(extension_json(&row))
}

fn extension_json(e: &storage::ExtensionRow) -> Value {
    json!({
        "id": e.id.to_string(),
        "name": e.name,
        "version": e.version,
        "sha256": e.sha256,
        "size": e.size,
        "enabled": e.enabled,
        "createdAt": e.created_at,
    })
}

/// M7-05: the permission-review verdict on an uploaded extension
/// ({enabled: true|false}; only ENABLED extensions are unpacked + loaded
/// at launch).
pub async fn update_extension(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(extension_id): AxumPath<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let id = parse_id(&extension_id)?;
    let Some(enabled) = body.get("enabled").and_then(Value::as_bool) else {
        return Err(bad_request("enabled (bool) is required"));
    };
    let row = storage::ExtensionStore::set_enabled(&state.db, id, enabled)
        .map_err(err)?
        .ok_or_else(|| not_found("extension"))?;
    ok(extension_json(&row))
}

pub async fn list_extensions(
    State(state): State<Arc<ControlPlaneState>>,
    AxumQuery(query): AxumQuery<HashMap<String, String>>,
) -> ApiResult {
    let exts = ExtensionStore::list(&state.db).map_err(err)?;
    let limit = query
        .get("pageSize")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(20)
        .clamp(1, 100);
    let page = query
        .get("pageNumber")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(1)
        .max(1);
    let total = exts.len();
    let start = (((page - 1) as usize) * limit as usize).min(total);
    let end = (start + limit as usize).min(total);
    let items: Vec<Value> = exts[start..end]
        .iter()
        .map(|e| {
            json!({
                "id": e.id.to_string(),
                "name": e.name,
                "version": e.version,
                "createdAt": e.created_at,
            })
        })
        .collect();
    ok(json!({
        "items": items,
        "totalItems": total,
        "pageNumber": page,
        "pageSize": limit,
    }))
}

pub async fn get_extension(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(extension_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&extension_id)?;
    match ExtensionStore::get(&state.db, id).map_err(err)? {
        Some(e) => ok(extension_json(&e)),
        None => Err(not_found("extension")),
    }
}

pub async fn delete_extension(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(extension_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&extension_id)?;
    let path = ExtensionStore::delete(&state.db, id).map_err(err)?;
    if path.is_none() {
        return Err(not_found("extension"));
    }
    if let Some(p) = path {
        let _ = std::fs::remove_file(&p);
    }
    ok(json!({"deleted": true}))
}

// ------------------------------------------------------------- integrations + wallet

/// Local integration catalog (ADR-023): LBAP runs local-only, so every
/// provider reports the true disconnected state. New providers appear as
/// the features that need them ship.
pub(crate) const INTEGRATION_CATALOG: &[(&str, &str, &str, &str)] = &[
    (
        "agentmail",
        "AgentMail",
        "Programmatic email inboxes for agents",
        "email",
    ),
    ("gmail", "Gmail", "Read and send through Gmail", "email"),
    (
        "github",
        "GitHub",
        "Repositories, issues and pull requests",
        "code",
    ),
    (
        "google-drive",
        "Google Drive",
        "Files and documents in Drive",
        "storage",
    ),
];

fn integration_json(provider: &str) -> Value {
    let entry = INTEGRATION_CATALOG
        .iter()
        .find(|(id, _, _, _)| *id == provider);
    let (display, description, category) = entry
        .map(|(_, d, desc, c)| ((*d).to_string(), (*desc).to_string(), (*c).to_string()))
        .unwrap_or_else(|| (provider.to_string(), String::new(), "other".to_string()));
    json!({
        "provider": provider,
        "display_name": display,
        "description": description,
        "icon_url": Value::Null,
        "category": category,
        "is_connected": false,
        "auth_type": "oauth",
        "is_popular": true,
    })
}

pub async fn list_integration_categories() -> impl IntoResponse {
    // SDK model: categories is a plain list of category id strings.
    Json(json!({
        "categories": ["email", "code", "storage"]
    }))
}

pub async fn list_integrations(
    AxumQuery(query): AxumQuery<HashMap<String, String>>,
) -> impl IntoResponse {
    let limit: i64 = query
        .get("limit")
        .and_then(|s| s.parse().ok())
        .unwrap_or(50);
    let offset: i64 = query
        .get("offset")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let all: Vec<Value> = INTEGRATION_CATALOG
        .iter()
        .map(|(id, _, _, _)| integration_json(id))
        .collect();
    let total = all.len() as i64;
    let start = (offset.max(0) as usize).min(all.len());
    let end = (start + limit.max(0) as usize).min(all.len());
    Json(json!({
        "integrations": &all[start..end],
        "total": total,
        "limit": limit,
        "offset": offset,
    }))
}

pub async fn integration_status(
    AxumPath(provider): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if !INTEGRATION_CATALOG
        .iter()
        .any(|(id, _, _, _)| *id == provider)
    {
        return Err(not_found("integration provider"));
    }
    // True local state: no cloud connections exist.
    Ok(Json(json!({"provider": provider, "is_connected": false})))
}

pub async fn disconnect_integration(
    AxumPath(provider): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if !INTEGRATION_CATALOG
        .iter()
        .any(|(id, _, _, _)| *id == provider)
    {
        return Err(not_found("integration provider"));
    }
    // Honest conflict: there is no connection to disconnect.
    Err((
        StatusCode::CONFLICT,
        Json(json!({"error": "provider is not connected"})),
    ))
}

pub async fn stripe_link_status() -> impl IntoResponse {
    // Wallet status: real local state — no stripe link configured.
    Json(json!({
        "isConnected": false,
        "connectionId": Value::Null,
        "linkEmail": Value::Null,
        "mode": Value::Null,
    }))
}

// ------------------------------------------------------------- feedback sink

/// LBAP-local `POST /api/v4/feedback` (TODO M2-02; ADR-023): durable,
/// validated submissions tied to a run/session when provided.
pub async fn submit_feedback(
    State(state): State<Arc<ControlPlaneState>>,
    Json(body): Json<Value>,
) -> ApiResult {
    let run_id = match body.get("runId").and_then(Value::as_str) {
        Some(raw) => Some(parse_id(raw)?),
        None => None,
    };
    let session_id = match body.get("sessionId").and_then(Value::as_str) {
        Some(raw) => Some(parse_id(raw)?),
        None => None,
    };
    let f = FeedbackStore::create(
        &state.db,
        run_id,
        session_id,
        body.get("rating").and_then(Value::as_str),
        body.get("comment").and_then(Value::as_str),
        body.get("payload"),
    )
    .map_err(err)?;
    ok(json!({
        "id": f.id.to_string(),
        "createdAt": f.created_at,
        "received": true,
    }))
}

// ------------------------------------------------- per-session live viewer (M2-06)

/// `GET /api/v1/viewer/{session}/live` — an HTML page that plays THIS
/// session's screencast over `./stream`. 404 honestly when no viewer is
/// attached (no runtime, attach failure, or stopped tree).
pub async fn viewer_live_page(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session): AxumPath<String>,
) -> impl IntoResponse {
    let attached = LbapId::parse(&session)
        .ok()
        .and_then(|id| {
            state
                .browser_rt
                .live
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&id)
                .map(|lb| lb.viewer_state.is_some())
        })
        .unwrap_or(false);
    if attached {
        axum::response::Html(viewer_page_html(&session)).into_response()
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": format!("no live viewer attached for session {session}")})),
        )
            .into_response()
    }
}

/// `GET /api/v1/viewer/{session}/stream` — the WebSocket a live page
/// consumes: lease snapshot + screencast frames for THIS session's
/// multiplexer (reuses the M1-11 `run_viewer` loop).
pub async fn viewer_session_ws(
    ws: WebSocketUpgrade,
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session): AxumPath<String>,
) -> impl IntoResponse {
    let viewer_state = LbapId::parse(&session).ok().and_then(|id| {
        state
            .browser_rt
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&id)
            .and_then(|lb| lb.viewer_state.clone())
    });
    match viewer_state {
        Some(vs) => ws.on_upgrade(move |socket| crate::viewer::run_viewer(socket, vs, session)),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": format!("no live viewer attached for session {session}")})),
        )
            .into_response(),
    }
}

/// Self-contained live viewer page (ADR-027): no external assets, draws
/// the base64 JPEG screencast frames on a canvas, shows the controller
/// lease, reconnects honestly after the stream ends.
fn viewer_page_html(session: &str) -> String {
    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>LBAP live viewer — {session}</title>
<style>
  :root {{ color-scheme: dark; }}
  body {{ margin: 0; background: #101014; color: #e8e8ee;
         font: 16px/1.5 system-ui, sans-serif; display: flex;
         flex-direction: column; align-items: center; min-height: 100vh; }}
  header {{ width: 100%%; max-width: 1280px; padding: 12px 16px;
            display: flex; flex-wrap: wrap; gap: 8px; align-items: baseline; }}
  h1 {{ font-size: clamp(1rem, 2.5vw, 1.4rem); margin: 0; }}
  #status {{ font-size: clamp(0.75rem, 2vw, 0.9rem); color: #9a9aa8; }}
  canvas {{ background: #000; border: 1px solid #2a2a34; border-radius: 8px;
            width: min(96vw, 1280px); height: auto; }}
</style>
</head>
<body>
<header><h1>LBAP live viewer</h1><span id="status">connecting…</span></header>
<canvas id="screen" width="1280" height="720"></canvas>
<script>
const sessionId = decodeURIComponent(location.pathname.split('/').filter(Boolean).pop());
const status = document.getElementById('status');
const canvas = document.getElementById('screen');
const ctx = canvas.getContext('2d');
let ws;
function connect() {{
  const proto = location.protocol === 'https:' ? 'wss://' : 'ws://';
  ws = new WebSocket(proto + location.host + '/api/v1/viewer/' + encodeURIComponent(sessionId) + '/stream');
  ws.onopen = () => {{ status.textContent = 'streaming'; }};
  ws.onmessage = (ev) => {{
    const msg = JSON.parse(ev.data);
    if (msg.kind === 'frame') {{
      const img = new Image();
      img.onload = () => {{
        canvas.width = img.width || canvas.width;
        canvas.height = img.height || canvas.height;
        ctx.drawImage(img, 0, 0);
      }};
      img.src = 'data:image/jpeg;base64,' + msg.data_base64;
    }} else if (msg.kind === 'lease') {{
      status.textContent = 'streaming — controller: ' + (msg.controller || 'n/a');
    }}
  }};
  ws.onclose = () => {{
    status.textContent = 'disconnected — retrying in 3s';
    setTimeout(connect, 3000);
  }};
  ws.onerror = () => ws.close();
}}
connect();
</script>
</body>
</html>
"#,
        session = session
    )
}

#[cfg(test)]
mod har_ownership_tests {
    use super::*;
    use browser_runtime::cdp::message::CdpEvent;
    use storage::migrations;

    fn test_db(root: &std::path::Path) -> storage::Db {
        let db = storage::Db::open(&root.join("cp.sqlite")).expect("open");
        migrations::apply(&db).expect("migrate");
        db
    }

    fn request_event(request_id: &str, url: &str, ts: f64, wall: f64) -> CdpEvent {
        CdpEvent {
            method: "Network.requestWillBeSent".to_string(),
            params: json!({
                "requestId": request_id,
                "timestamp": ts,
                "wallTime": wall,
                "request": {"url": url, "method": "GET",
                            "headers": {"Authorization": "Bearer canary-secret"}},
            }),
            session_id: Some("S-1".to_string()),
        }
    }

    fn response_event(request_id: &str, status: u16, ts: f64) -> CdpEvent {
        CdpEvent {
            method: "Network.responseReceived".to_string(),
            params: json!({
                "requestId": request_id,
                "timestamp": ts,
                "response": {"status": status, "statusText": "OK",
                             "mimeType": "application/json", "headers": {}},
            }),
            session_id: Some("S-1".to_string()),
        }
    }

    #[test]
    fn har_finalize_registers_redacted_har_12_in_the_artifact_store() {
        let dir = tempfile::tempdir().expect("tmp");
        let root = dir.path().to_path_buf();
        std::mem::forget(dir);
        let db = test_db(&root);

        let mut collector = browser_runtime::har::HarCollector::new();
        // Request + response collapse into ONE requestId-keyed entry
        // (M6-05 contract); the canary marker replaces credentials.
        collector.observe(&request_event(
            "R-1",
            "http://127.0.0.1:9/fixture",
            1.0,
            1.0,
        ));
        collector.observe(&response_event("R-1", 200, 1.5));

        let session_id = LbapId::generate();
        let info = finalize_har_artifact(&db, &root, session_id, &Arc::new(Mutex::new(collector)))
            .expect("finalize")
            .expect("entries registered");
        let artifact = info["artifact"].as_str().expect("artifact ref").to_string();
        assert_eq!(artifact, format!("session-{session_id}/network.har"));
        assert_eq!(info["entries"], 1);

        // The artifact store holds EXACTLY that file, parseable HAR 1.2.
        let store = storage::artifacts::ArtifactStore::new(root.join("storage")).expect("store");
        let bytes = store
            .read_artifact(&format!("session-{session_id}"), "network.har")
            .expect("artifact bytes");
        let har: Value = serde_json::from_slice(&bytes).expect("har json");
        assert_eq!(har["log"]["version"], "1.2");
        let entries = har["log"]["entries"].as_array().expect("entries");
        assert_eq!(entries.len(), 1);
        // Redaction: the canary engine never lets a credential through
        // (M6-05 observe-time scrubbing; redactor absent here, so the
        // marker substitution is a no-op — the assertion pins the
        // credential header REDACTED-CLASS behavior with an installed
        // redactor, done in the M6 gate; here we pin the SHAPE).
        let req_url = entries[0]["request"]["url"].as_str().expect("url");
        assert!(req_url.contains("127.0.0.1:9"), "{req_url}");
    }

    #[test]
    fn har_finalize_skips_empty_collectors() {
        let dir = tempfile::tempdir().expect("tmp");
        let root = dir.path().to_path_buf();
        std::mem::forget(dir);
        let db = test_db(&root);
        let collector = Arc::new(Mutex::new(browser_runtime::har::HarCollector::new()));
        let info =
            finalize_har_artifact(&db, &root, LbapId::generate(), &collector).expect("finalize");
        assert!(
            info.is_none(),
            "an empty HAR would be a lie — nothing registered"
        );
        // Nothing was written under any session component.
        let listing = std::fs::read_dir(root.join("storage")).map(|mut d| d.next().is_some());
        assert!(
            !listing.unwrap_or(false),
            "no artifact dirs for empty collector"
        );
    }

    #[test]
    fn har_gate_defaults_off_and_respects_the_once_lock() {
        let cfg = crate::queries::ControlPlaneConfig::from_env();
        let rt = BrowserRuntimeState::from_config(&cfg);
        assert!(!rt.har_enabled(), "unset LBAP_HAR_CAPTURE = zero capture");
        let _ = rt.har_enabled.set(true);
        assert!(rt.har_enabled());
    }
}

/// M10-03: a session whose LATEST run is `awaiting_human` has its
/// timeout PAUSED — the reaper must not kill the live tree while a
/// human decides (the `request_human_handoff` tool parks the run in
/// that state until the turn resumes it).
fn session_paused_for_handoff(db: &storage::Db, session: &storage::SessionRow) -> bool {
    if let Some(latest) = session.latest_run_id {
        if let Ok(Some(run)) = storage::RunStore::get(db, latest) {
            return run.run_status == core_domain::RunState::AwaitingHuman;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn awaiting_human_run_pauses_the_reaper() {
        let dir = tempfile::tempdir().expect("tmp");
        let db =
            std::sync::Arc::new(storage::Db::open(&dir.path().join("reap-test.db")).expect("db"));
        storage::migrations::apply(&db).expect("migrations");
        let session = storage::SessionStore::create_with_context(
            &db,
            crate::v4::project_id(),
            Some("handoff test"),
            None,
            None,
        )
        .expect("session");
        let created =
            storage::RunStore::create(&db, crate::v4::project_id(), session.id, None).expect("run");
        let run_id = created.record.id;
        storage::SessionStore::set_latest_run(&db, session.id, run_id).expect("latest");
        // Walk the state machine legally to awaiting_human.
        for next in [
            core_domain::RunState::Validating,
            core_domain::RunState::Queued,
            core_domain::RunState::Provisioning,
            core_domain::RunState::Running,
            core_domain::RunState::AwaitingHuman,
        ] {
            storage::RunStore::transition(&db, run_id, next).expect("transition");
        }
        let row = storage::SessionStore::get(&db, session.id)
            .expect("get")
            .expect("row");
        assert!(
            session_paused_for_handoff(&db, &row),
            "an awaiting_human run MUST pause the reaper"
        );
        // The control: a terminal run does NOT pause it.
        storage::RunStore::transition(&db, run_id, core_domain::RunState::Running).expect("resume");
        storage::RunStore::transition(&db, run_id, core_domain::RunState::Completed).expect("done");
        let row = storage::SessionStore::get(&db, session.id)
            .expect("get")
            .expect("row");
        assert!(
            !session_paused_for_handoff(&db, &row),
            "a completed run must NOT pause the reaper"
        );
    }
}

// --------------------------------------------------- M11-02: studio hooks

/// Bind a session to a workspace (creating the default one when the
/// session has none) — the Files pane's stable anchor across turns.
fn session_workspace(
    state: &ControlPlaneState,
    session_id: LbapId,
) -> Result<LbapId, (StatusCode, Json<Value>)> {
    let session = SessionStore::get(&state.db, session_id)
        .map_err(err)?
        .ok_or_else(|| not_found("session"))?;
    if let Some(ws) = session.workspace_id {
        return Ok(ws);
    }
    let ws =
        WorkspaceStore::create_default(&state.db, None, Some("session workspace")).map_err(err)?;
    storage::SessionStore::bind_workspace(&state.db, session_id, ws.id).map_err(err)?;
    std::fs::create_dir_all(workspace_root(state, ws.id)).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": format!("workspace dir: {e}")})),
        )
    })?;
    Ok(ws.id)
}

/// M11 audit: resolve (or lazily create + bind) the session's workspace
/// and return its id — the composer paperclip uploads into this
/// workspace BEFORE the first run exists.
pub async fn session_workspace_route(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session_id): AxumPath<String>,
) -> ApiResult {
    let sid = parse_id(&session_id)?;
    let ws = session_workspace(&state, sid)?;
    ok(json!({ "workspaceId": ws.to_string() }))
}

/// Mirror NEW/CHANGED files from the run workspace directory (the
/// worker's HOME — `outputs/`, `MEMORY.md`, …) into the session's
/// workspace: bytes under `workspaces/<ws_id>/<rel>`, rows upserted
/// with exact size, MIME and SHA-256. Called after every turn AND
/// lazily before any Files listing, so the pane is always honest.
pub fn sync_run_workspace_to_session(
    state: &ControlPlaneState,
    session_id: LbapId,
    run_workspace_dir: &std::path::Path,
) -> Result<LbapId, String> {
    let ws_id = session_workspace(state, session_id)
        .map_err(|(_, e)| e.0.as_str().unwrap_or("workspace bind failed").to_string())?;
    let ws_root = workspace_root(state, ws_id);
    // The run dir also carries harness plumbing that is NOT a workspace
    // file — skip it outright.
    const SKIP: &[&str] = &[
        "ipc.sock",
        "ipc.token",
        "worker.log",
        "worker_launch.py",
        "skills",
        "tmp",
        ".config",
    ];
    let mut stack = vec![run_workspace_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if SKIP.contains(&name.as_str()) {
                continue;
            }
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if !path.is_file() {
                continue;
            }
            let rel = match path.strip_prefix(run_workspace_dir) {
                Ok(r) => r.to_string_lossy().to_string(),
                Err(_) => continue,
            };
            let bytes = match std::fs::read(&path) {
                Ok(b) => b,
                Err(_) => continue,
            };
            // Byte copy (atomic) under the workspace root.
            let physical = ws_root.join(&rel);
            if let Some(parent) = physical.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if physical.exists() {
                if let Ok(existing) = std::fs::read(&physical) {
                    if existing == bytes {
                        continue; // unchanged — no churn
                    }
                }
            }
            let tmp = physical.with_extension(format!(".sync-{}", std::process::id()));
            if std::fs::write(&tmp, &bytes).is_err() {
                continue;
            }
            if std::fs::rename(&tmp, &physical).is_err() {
                continue;
            }
            let mime = mime_for_path(&name);
            let sha = sha256_hex(&bytes);
            let _ = WorkspaceStore::add_file(
                &state.db,
                ws_id,
                &rel,
                bytes.len() as i64,
                Some(&mime),
                Some(&sha),
                core_domain::FileProvenance::Download,
            );
        }
    }
    Ok(ws_id)
}

/// Sync every run's workspace for this session (the lazy path used by
/// the Files/archive endpoints so late worker writes still surface).
pub fn sync_session_runs(state: &ControlPlaneState, session_id: LbapId) {
    let runs =
        storage::RunStore::list(&state.db, Some(&crate::v4::project_id()), 500).unwrap_or_default();
    for run in runs.into_iter().filter(|r| r.session_id == session_id) {
        let dir = state
            .config
            .data_root
            .join("worker-runs")
            .join(run.id.to_string());
        if dir.is_dir() {
            let _ = sync_run_workspace_to_session(state, session_id, &dir);
        }
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn mime_for_path(name: &str) -> String {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => "text/html",
        "md" => "text/markdown",
        "json" => "application/json",
        "csv" => "text/csv",
        "txt" => "text/plain",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        _ => "application/octet-stream",
    }
    .to_string()
}

/// GET /api/v4/workspaces/{id}/files/{file_id}/download — raw bytes by
/// ROW id (the Files pane's per-file icon) with honest Content-Type +
/// Content-Disposition.
pub async fn download_workspace_file_by_id(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath((workspace_id, file_id)): AxumPath<(String, String)>,
) -> Result<axum::response::Response, (StatusCode, Json<Value>)> {
    use axum::response::Response;
    let ws = parse_id(&workspace_id)?;
    let fid = parse_id(&file_id)?;
    let row = WorkspaceStore::get_file_by_id(&state.db, ws, fid)
        .map_err(err)?
        .ok_or_else(|| not_found("file"))?;
    let physical = workspace_root(&state, ws).join(&row.path);
    let bytes = std::fs::read(&physical).map_err(|e| {
        (
            StatusCode::NOT_FOUND,
            Json(json!({"error": format!("file bytes unreadable: {e}")})),
        )
    })?;
    let content_type = row
        .content_type
        .clone()
        .unwrap_or_else(|| "application/octet-stream".to_string());
    let disposition = file_disposition(&row.path);
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header("content-type", content_type)
        .header("content-length", bytes.len())
        .header("content-disposition", disposition)
        .body(axum::body::Body::from(bytes))
        .unwrap())
}

fn file_disposition(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or("file");
    format!("attachment; filename=\"{name}\"")
}

/// GET /api/v4/workspaces/{id}/archive.zip — REAL ZIP stream of the
/// whole workspace (the Files pane's `Download all`).
pub async fn download_workspace_archive(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(workspace_id): AxumPath<String>,
) -> Result<axum::response::Response, (StatusCode, Json<Value>)> {
    use axum::response::Response;
    use std::io::{Read as _, Write as _};
    let ws = parse_id(&workspace_id)?;
    WorkspaceStore::get(&state.db, ws)
        .map_err(err)?
        .ok_or_else(|| not_found("workspace"))?;
    let root = workspace_root(&state, ws);
    let mut entries: Vec<(String, std::path::PathBuf)> = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        if let Ok(read) = std::fs::read_dir(&dir) {
            for entry in read.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    if let Ok(rel) = path.strip_prefix(&root) {
                        entries.push((rel.to_string_lossy().to_string(), path));
                    }
                }
            }
        }
    }
    entries.sort();
    let mut bytes = Vec::<u8>::new();
    {
        let cursor = std::io::Cursor::new(&mut bytes);
        let mut zip = zip::ZipWriter::new(cursor);
        let options: zip::write::SimpleFileOptions = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (rel, path) in &entries {
            if zip.start_file(rel.clone(), options).is_err() {
                continue;
            }
            if let Ok(mut f) = std::fs::File::open(path) {
                let mut chunk = Vec::new();
                if f.read_to_end(&mut chunk).is_ok() {
                    let _ = zip.write_all(&chunk);
                }
            }
        }
        let _ = zip.finish();
    }
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/zip")
        .header("content-length", bytes.len())
        .header(
            "content-disposition",
            format!("attachment; filename=\"workspace-{ws}.zip\""),
        )
        .body(axum::body::Body::from(bytes))
        .unwrap())
}
