//! M7-01 (ADR-057): real worker wiring — managed Chromium sessions +
//! `python/host_worker` processes over `agent-runtime::ipc_server`.
//!
//! Availability gate: uv resolved + worker checkout present + a Chromium
//! executable resolves. Hermetic environments keep the honest
//! `Unavailable*` defaults (no behavior change for existing tests).

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use agent_runtime::{PinnedRunHandler, ServedOutcome, SessionIpcServer};
use core_domain::{EventKind, LbapId, ProfileLease, RunState};
use serde_json::{json, Value};
use storage::{EventStore, RunStore, SessionPatch, SessionStore};
use teams::ProduceInput;
use workflow_engine::StepDef;
use workflow_engine::StepRunner;

use crate::queries::ControlPlaneState;
use crate::v4b::{self, LiveBrowser};

/// A drive request, straight from the v4 create surface / step runner.
#[derive(Debug, Clone)]
pub struct DriveRequest {
    pub run_id: LbapId,
    pub task: String,
    pub model: String,
    pub session_id: LbapId,
    pub idempotency_key: Option<String>,
    pub skills: Vec<String>,
}

/// One driveable worker: the child leads its own process group (same
/// discipline as Chromium), so cancel is a group kill by pgid.
pub struct HostWorkerRuntime {
    db: Arc<storage::Db>,
    worker_dir: PathBuf,
    uv: PathBuf,
    children: Mutex<HashMap<String, u32>>,
}

impl HostWorkerRuntime {
    /// `Some` only when the host can REALLY run workers: uv + worker
    /// checkout + resolvable Chromium (the executable gate keeps
    /// hermetic test environments deterministic — ADR-057 §2).
    #[must_use]
    pub fn from_config(
        db: Arc<storage::Db>,
        config: &crate::queries::ControlPlaneConfig,
        chromium_available: bool,
    ) -> Option<Arc<Self>> {
        let uv = config.uv.clone()?;
        let worker_dir = config.worker_dir.clone()?;
        if !worker_dir.join("worker.py").is_file() {
            return None;
        }
        if !chromium_available {
            return None;
        }
        Some(Arc::new(Self {
            db,
            worker_dir,
            uv,
            children: Mutex::new(HashMap::new()),
        }))
    }

    /// Install into the serve state: the `BrowserRuntimeState` worker
    /// slot. Called once from `control_plane_router_in`.
    pub fn install(state: &Arc<ControlPlaneState>) -> Option<Arc<Self>> {
        let chromium_available = state.browser_rt.executable.is_some();
        let runtime = Self::from_config(Arc::clone(&state.db), &state.config, chromium_available)?;
        let _ = state.browser_rt.worker.set(Some(Arc::clone(&runtime)));
        Some(runtime)
    }

    /// Kill a run's worker process group, if one is alive. Returns
    /// whether a child was registered for this run.
    #[must_use]
    pub fn cancel(&self, run_id: &str) -> bool {
        let pgid = {
            let map = self
                .children
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.get(run_id).copied()
        };
        match pgid {
            Some(pgid) => browser_runtime::supervisor::kill_process_group(pgid),
            None => false,
        }
    }

    /// The worker module dir (the python checkout root is its parent —
    /// `host_worker.worker` resolves from there).
    fn python_root(&self) -> Result<PathBuf, String> {
        self.worker_dir
            .parent()
            .map(|p| p.to_path_buf())
            .ok_or_else(|| format!("worker_dir {} has no parent", self.worker_dir.display()))
    }

    fn model_spec(&self, model: &str) -> Value {
        let base = std::env::var("LBAP_LLM_BASE_URL")
            .unwrap_or_else(|_| format!("{}/v1", self.base_llm_url()));
        let name = if model.trim().is_empty() {
            std::env::var("LBAP_LLM_MODEL").unwrap_or_else(|_| "local-model".to_string())
        } else {
            model.to_string()
        };
        json!({
            "model": name,
            "base_url": base,
            "api_key": std::env::var("LBAP_LLM_API_KEY").unwrap_or_else(|_| "local".to_string()),
        })
    }

    fn base_llm_url(&self) -> String {
        std::env::var("LBAP_LMSTUDIO_URL").unwrap_or_else(|_| "http://127.0.0.1:1234".to_string())
    }

    /// Spawn the worker + serve its IPC session to completion. The run's
    /// terminal verdict is persisted by the pinned handler over IPC; a
    /// broken IPC surface force-fails the run honestly.
    pub async fn drive_run(
        self: &Arc<Self>,
        state: Arc<ControlPlaneState>,
        req: DriveRequest,
        followups: Vec<(String, Option<String>)>,
    ) -> Result<ServedOutcome, String> {
        let run_id_s = req.run_id.to_string();
        // 1. Browser: the session's live tree, or a managed headless one.
        let cdp_http = self.ensure_session_browser(&state, req.session_id).await?;
        // 2. Session IPC: socket + one-time token under the run dir.
        let session_dir = state.config.data_root.join("worker-runs").join(&run_id_s);
        let server = SessionIpcServer::bind(&session_dir).map_err(|e| e.to_string())?;
        // ADR-057: the worker's stderr is durable diagnostics — a file
        // next to the socket, not a lost pipe (M7-02b debugging paid
        // for this three times over).
        let worker_log = std::fs::File::create(session_dir.join("worker.log"))
            .map_err(|e| format!("worker log: {e}"))?;
        let worker_log_err = worker_log
            .try_clone()
            .map_err(|e| format!("worker log clone: {e}"))?;
        let mut handler = PinnedRunHandler::new(Arc::clone(&self.db), run_id_s.clone());
        // 3. Follow-up queue: pushed tasks, then channel close -> bye.
        let (task_tx, task_rx) = tokio::sync::mpsc::channel::<(String, Option<String>)>(8);
        for fu in followups {
            task_tx
                .send(fu)
                .await
                .map_err(|_| "follow-up queue closed".to_string())?;
        }
        drop(task_tx);
        // 4. Spawn the worker process (env contract = ADR-021 / M1 gate).
        let python_root = self.python_root()?;
        let mut cmd = tokio::process::Command::new(&self.uv);
        cmd.args([
            "run",
            "--frozen",
            "python",
            "-m",
            "host_worker.worker",
            "--serve",
        ])
        .current_dir(&python_root)
        .env("LBAP_IPC_SOCKET", server.socket_path())
        .env("LBAP_IPC_TOKEN_FILE", server.token_file_path())
        .env("LBAP_SESSION_CDP_URL", &cdp_http)
        .env(
            "LBAP_MODEL_SPEC_JSON",
            self.model_spec(&req.model).to_string(),
        )
        .env("LBAP_RUN_TASK", &req.task)
        .env("LBAP_WORKER_KEEP_ALIVE", "1")
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", std::env::var("HOME").unwrap_or_default())
        .env("UV_FROZEN", "1")
        .env("ANONYMIZED_TELEMETRY", "false")
        .env("BROWSER_USE_NO_UPDATE_CHECK", "1")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(worker_log_err)
        .kill_on_drop(true)
        .process_group(0);
        if !req.skills.is_empty() {
            cmd.env("LBAP_SKILLS", req.skills.join(","))
                .env("LBAP_SKILLS_DIR", state.config.data_root.join("skills"));
        }
        if let Some(key) = &req.idempotency_key {
            cmd.env("LBAP_RUN_IDEMPOTENCY_KEY", key);
        }
        // M7-02: the independent judge is supervisor-configured env the
        // worker inherits (absent = worker's honest no-op).
        if let Ok(v) = std::env::var("LBAP_INDEPENDENT_JUDGE") {
            cmd.env("LBAP_INDEPENDENT_JUDGE", v);
        }
        if let Ok(v) = std::env::var("LBAP_JUDGE_SPEC_JSON") {
            cmd.env("LBAP_JUDGE_SPEC_JSON", v);
        }
        let mut child = cmd.spawn().map_err(|e| format!("worker spawn: {e}"))?;
        // With process_group(0) the child LEADS its group: pid == pgid.
        let pgid = child.id().ok_or("worker child vanished before pid")?;
        self.children
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(run_id_s.clone(), pgid);
        // 5. Serve to completion (worker drives turns + verdicts).
        let served = server.serve_with_tasks(&mut handler, task_rx).await;
        // 6. Reap: the worker exits politely after `bye`; a laggard
        //    gets SIGKILL after the grace window.
        let reap = tokio::time::timeout(Duration::from_secs(10), child.wait()).await;
        if !matches!(reap, Ok(Ok(_))) {
            let _ = child.start_kill();
            let _ = child.wait().await;
        }
        self.children
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&run_id_s);
        let outcome = served.map_err(|e| e.to_string())?;
        // 7. Force-fail ONLY on a broken IPC surface: a polite
        //    Shutdown/ClientClosed means the worker persisted its own
        //    verdict; a protocol error means the session never completed.
        if matches!(
            outcome,
            ServedOutcome::Shutdown | ServedOutcome::ClientClosed
        ) {
            Ok(outcome)
        } else {
            force_fail(
                &self.db,
                req.run_id,
                "worker session ended with a protocol error",
            )?;
            Ok(outcome)
        }
    }

    /// The session's live browser cdp HTTP endpoint, launching a managed
    /// headless tree when the session has none (ADR-057 §2: same launch
    /// primitives as the browsers handler, minus viewer attach).
    async fn ensure_session_browser(
        &self,
        state: &Arc<ControlPlaneState>,
        session_id: LbapId,
    ) -> Result<String, String> {
        if let Some(port) = state
            .browser_rt
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&session_id)
            .and_then(|live| live.cdp_port)
        {
            return Ok(format!("http://127.0.0.1:{port}"));
        }
        self.launch_managed_browser(state, session_id).await
    }

    async fn launch_managed_browser(
        &self,
        state: &Arc<ControlPlaneState>,
        session_id: LbapId,
    ) -> Result<String, String> {
        let Some(executable) = state.browser_rt.executable.clone() else {
            return Err(
                "no chromium executable resolved; cannot launch a browser for the run".into(),
            );
        };
        let supervisor = Arc::clone(&state.browser_rt.supervisor);
        let profile_id = LbapId::generate();
        let lease = Arc::new(Mutex::new(ProfileLease::new(profile_id)));
        lease
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .acquire(session_id)
            .map_err(|e| format!("profile lease: {e}"))?;
        let mut opts = v4b::launch_options(state.config.sandbox_mode)?;
        // M7-05: the runner-launched tree honors the session's browser
        // settings too (extensions + launch flags) — one row fetch, the
        // same resolve path as the browsers handler.
        if let Ok(Some(s)) = SessionStore::get(&state.db, session_id) {
            let meta = s.metadata.clone().unwrap_or_else(|| json!({}));
            let (ext_dirs, _ext_skipped) = v4b::resolve_launch_extensions(state, &meta);
            if !ext_dirs.is_empty() {
                opts.load_extensions = ext_dirs;
            }
            if meta.get("allowResizing").and_then(Value::as_str) == Some("false") {
                opts.allow_resizing = Some(false);
                let w = meta
                    .get("browserScreenWidth")
                    .and_then(Value::as_str)
                    .and_then(|s| s.parse::<u32>().ok())
                    .unwrap_or(1280);
                let h = meta
                    .get("browserScreenHeight")
                    .and_then(Value::as_str)
                    .and_then(|s| s.parse::<u32>().ok())
                    .unwrap_or(720);
                opts.window_size = Some((w, h));
            }
            if meta.get("pdfRendererEnabled").and_then(Value::as_str) == Some("false") {
                opts.pdf_renderer_enabled = Some(false);
            }
        }
        let lease_for_launch = Arc::clone(&lease);
        let launched = tokio::task::spawn_blocking(move || {
            let guard = lease_for_launch
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            supervisor.launch(&guard, session_id, &executable, &opts)
        })
        .await
        .map_err(|e| format!("launch task panicked: {e}"))?;
        let handle = launched.map_err(|e| e.to_string())?;
        let port = handle
            .cdp_port
            .ok_or("DevToolsActivePort missing after launch")?;
        let cdp_url = match (&handle.cdp_port, &handle.ws_path) {
            (Some(_), Some(ws_path)) => format!("ws://127.0.0.1:{port}{ws_path}"),
            _ => String::new(),
        };
        // M7-02b (ADR-058): the runner-launched tree gets the same
        // viewer attach (its gateway is the HAR capture seam) — failure
        // is honest and non-fatal: the browser still runs, worker
        // drives CDP directly, only the live URL stays null.
        // M7-03 (ADR-059): subscribe the recorder BEFORE the move; the
        // handle escapes the attach arm and keys into the live slot
        // right after the insert.
        let mut recording_handle = None;
        let (viewer, viewer_state, live_url, gateway_for_har) =
            match crate::v4b::attach_session_viewer(port).await {
                Ok((attached, vs)) => {
                    let gateway = Arc::clone(&attached.gateway);
                    recording_handle = state.browser_rt.spawn_recording(session_id, &attached);
                    (
                        Some(attached),
                        Some(vs),
                        Some(format!(
                            "http://127.0.0.1/api/v1/viewer/{}/live",
                            session_id
                        )),
                        Some(gateway),
                    )
                }
                Err(_what) => (None, None, None, None),
            };
        state
            .browser_rt
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                session_id,
                LiveBrowser {
                    handle,
                    lease,
                    profile_id,
                    cdp_url,
                    cdp_port: Some(port),
                    viewer,
                    viewer_state,
                    live_url,
                    har: None,
                    recording: None,
                },
            );
        if let Some(gateway) = gateway_for_har {
            state.browser_rt.start_har_capture(session_id, gateway);
        }
        if let Some(handle) = recording_handle {
            state.browser_rt.set_recording(session_id, handle);
        }
        // Mirror the browsers-handler session metadata (reaper reads it).
        if let Ok(Some(s)) = SessionStore::get(&state.db, session_id) {
            let mut metadata = s.metadata.clone().unwrap_or_else(|| json!({}));
            metadata["browserLaunched"] = json!("true");
            metadata["browserHeadless"] = json!("true");
            metadata["browserProfileId"] = json!(profile_id.to_string());
            let patch = SessionPatch {
                title: None,
                task: None,
                metadata: Some(metadata),
                cost_cap_usd: None,
                clear_cost_cap: false,
            };
            let _ = SessionStore::update(&state.db, session_id, &patch);
        }
        Ok(format!("http://127.0.0.1:{port}"))
    }
}

/// Honest force-fail for a run whose worker surface broke (never
/// overrides the worker's own verdict — only fills a missing terminal).
pub(crate) fn force_fail(db: &storage::Db, run_id: LbapId, reason: &str) -> Result<(), String> {
    let row = RunStore::get(db, run_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("run {run_id} not found"))?;
    if matches!(
        row.run_status,
        RunState::Completed | RunState::Failed | RunState::TimedOut | RunState::Cancelled
    ) {
        return Ok(()); // terminal already — nothing to force
    }
    RunStore::transition(db, run_id, RunState::Failed).map_err(|e| e.to_string())?;
    EventStore::append_for_run(
        db,
        run_id,
        EventKind::RunFailed,
        json!({ "from": row.run_status.to_string(), "to": "failed", "reason": reason }),
    )
    .map(|_| ())
    .map_err(e_string)
}

fn e_string(e: impl std::fmt::Display) -> String {
    e.to_string()
}

// ------------------------------------------------------------------
// Real step / task runners (the Unavailable* replacements).
// ------------------------------------------------------------------

/// Runs a workflow step as a REAL agent run: a fresh session + run row,
/// a managed browser, a spawned worker, the full IPC event stream.
pub struct RealStepRunner {
    pub runtime: Arc<HostWorkerRuntime>,
    /// Filled after `Arc<ControlPlaneState>` exists (ADR-057 §2 wiring).
    pub state: OnceLock<Arc<ControlPlaneState>>,
}

impl RealStepRunner {
    pub fn attach_state(&self, state: Arc<ControlPlaneState>) {
        let _ = self.state.set(state);
    }

    fn drive_blocking(&self, task: &str) -> Result<Value, String> {
        let state = self
            .state
            .get()
            .cloned()
            .ok_or_else(|| "step runner has no control-plane state attached".to_string())?;
        let runtime = Arc::clone(&self.runtime);
        let task = task.to_string();
        // The engine calls run() from INSIDE async handlers on the
        // multi-thread runtime — block_in_place + block_on is the
        // sanctioned offload (ADR-057 §2).
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(async move {
                let session = storage::SessionStore::create_with_context(
                    &state.db,
                    crate::v4::project_id(),
                    Some(&task),
                    None,
                    None,
                )
                .map_err(|e| e.to_string())?;
                let created =
                    storage::RunStore::create(&state.db, crate::v4::project_id(), session.id, None)
                        .map_err(|e| e.to_string())?;
                let run = &created.record;
                RunStore::set_task(&state.db, run.id, &task).map_err(|e| e.to_string())?;
                let req = DriveRequest {
                    run_id: run.id,
                    task,
                    model: String::new(),
                    session_id: session.id,
                    idempotency_key: None,
                    skills: Vec::new(),
                };
                runtime
                    .drive_run(Arc::clone(&state), req, Vec::new())
                    .await?;
                let row = RunStore::get(&state.db, run.id)
                    .map_err(|e| e.to_string())?
                    .ok_or("step run vanished")?;
                if row.run_status != RunState::Completed {
                    return Err(format!("step run ended {}", row.run_status));
                }
                let result = row.final_result.unwrap_or_default();
                match serde_json::from_str::<Value>(&result) {
                    Ok(v) => Ok(v),
                    Err(_) => Ok(Value::String(result)),
                }
            })
        })
    }
}

impl StepRunner for RealStepRunner {
    fn run(&self, step: &StepDef) -> Result<Value, String> {
        let task = step
            .payload
            .get("task")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| step.payload.to_string());
        self.drive_blocking(&task)
    }
}

/// Runs a team task as a REAL agent run. The task description is
/// resolved from the team specs (the local team set is small); the
/// final result lands in the run row AND as a workspace-anchored
/// sha256 `ProduceInput` for the artifact ledger.
pub struct RealTaskRunner {
    pub runtime: Arc<HostWorkerRuntime>,
    pub state: OnceLock<Arc<ControlPlaneState>>,
}

impl RealTaskRunner {
    pub fn attach_state(&self, state: Arc<ControlPlaneState>) {
        let _ = self.state.set(state);
    }

    /// The team spec is DECLARATIVE (TaskSpec: id/agent/produces/consumes
    /// — no prose field exists, ADR-057 §2): the worker instruction is
    /// composed from that contract, and the run's verdict is REAL.
    fn task_instruction(task_id: &str, agent: &str, produces: &[String]) -> String {
        format!(
            "Complete team task '{task_id}' as agent '{agent}'. Produce the declared artifacts: {}. Report the outcome concisely.",
            if produces.is_empty() {
                "(none declared)".to_string()
            } else {
                produces.join(", ")
            }
        )
    }

    fn drive_blocking(
        &self,
        task_id: &str,
        agent: &str,
        produces: &[String],
    ) -> Result<Vec<ProduceInput>, String> {
        let state = self
            .state
            .get()
            .cloned()
            .ok_or_else(|| "task runner has no control-plane state attached".to_string())?;
        let runtime = Arc::clone(&self.runtime);
        let task = Self::task_instruction(task_id, agent, produces);
        let task_id = task_id.to_string();
        let produces: Vec<String> = produces.to_vec();
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(async move {
                let session = storage::SessionStore::create_with_context(
                    &state.db,
                    crate::v4::project_id(),
                    Some(&task),
                    None,
                    None,
                )
                .map_err(|e| e.to_string())?;
                let created =
                    storage::RunStore::create(&state.db, crate::v4::project_id(), session.id, None)
                        .map_err(|e| e.to_string())?;
                let run = &created.record;
                RunStore::set_task(&state.db, run.id, &task).map_err(|e| e.to_string())?;
                let req = DriveRequest {
                    run_id: run.id,
                    task,
                    model: String::new(),
                    session_id: session.id,
                    idempotency_key: None,
                    skills: Vec::new(),
                };
                runtime
                    .drive_run(Arc::clone(&state), req, Vec::new())
                    .await?;
                let row = RunStore::get(&state.db, run.id)
                    .map_err(|e| e.to_string())?
                    .ok_or("task run vanished")?;
                if row.run_status != RunState::Completed {
                    return Err(format!("task run ended {}", row.run_status));
                }
                let result = row.final_result.clone().unwrap_or_default();
                // The declared artifact: content = the run's final result.
                let mut out = Vec::new();
                for name in &produces {
                    let file = state
                        .config
                        .data_root
                        .join("task-artifacts")
                        .join(format!("{task_id}-{name}"));
                    if let Some(dir) = file.parent() {
                        let _ = std::fs::create_dir_all(dir);
                    }
                    std::fs::write(&file, &result).map_err(|e| e.to_string())?;
                    let digest = sha256_hex(result.as_bytes());
                    out.push(ProduceInput {
                        artifact: name.clone(),
                        sha256: digest,
                        workspace_file_id: None,
                    });
                }
                Ok(out)
            })
        })
    }
}

impl teams::TaskRunner for RealTaskRunner {
    fn run_task(
        &self,
        task_id: &str,
        agent: &str,
        produces: &[String],
    ) -> Result<Vec<ProduceInput>, String> {
        self.drive_blocking(task_id, agent, produces)
    }
}

/// sha256, lowercase hex (no new dependency — ring is already in the
/// workspace via rustls; reuse storage's digest helper when present).
fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(data);
    let d = h.finalize();
    d.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queries::ControlPlaneConfig;

    fn config(uv: Option<PathBuf>, worker_dir: Option<PathBuf>) -> ControlPlaneConfig {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        std::mem::forget(dir);
        ControlPlaneConfig {
            data_root: root.join("data"),
            browsers_cache_root: root.join("browsers"),
            chromium_path: None,
            worker_dir,
            uv,
            lm_studio_url: "http://127.0.0.1:1234".into(),
            ollama_url: "http://127.0.0.1:11434".into(),
            browser_session_timeout_secs: 3_600,
            share_ttl_secs: 86_400,
            captcha_solver_url: None,
            sandbox_mode: policy_security::SandboxMode::TrustedHost,
            egress_proxy_enabled: false,
        }
    }

    fn fake_db(root: &std::path::Path) -> Arc<storage::Db> {
        std::fs::create_dir_all(root).expect("root");
        let db = storage::Db::open(&root.join("t.sqlite")).expect("open");
        storage::migrations::apply(&db).expect("migrate");
        Arc::new(db)
    }

    #[test]
    fn unavailable_without_uv() {
        let root = tempfile::tempdir().expect("tmp");
        let cfg = config(None, Some(root.path().join("worker")));
        assert!(HostWorkerRuntime::from_config(fake_db(root.path()), &cfg, true).is_none());
    }

    #[test]
    fn unavailable_without_worker_checkout() {
        let root = tempfile::tempdir().expect("tmp");
        let cfg = config(Some(PathBuf::from("/usr/bin/uv")), None);
        assert!(HostWorkerRuntime::from_config(fake_db(root.path()), &cfg, true).is_none());
    }

    #[test]
    fn unavailable_when_worker_py_missing() {
        let root = tempfile::tempdir().expect("tmp");
        let dir = root.path().join("host_worker");
        std::fs::create_dir_all(&dir).expect("dir"); // exists, but no worker.py
        let cfg = config(Some(PathBuf::from("/usr/bin/uv")), Some(dir));
        assert!(HostWorkerRuntime::from_config(fake_db(root.path()), &cfg, true).is_none());
    }

    #[test]
    fn unavailable_without_chromium_even_when_worker_present() {
        let root = tempfile::tempdir().expect("tmp");
        let dir = root.path().join("host_worker");
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join("worker.py"), "# gate").expect("write");
        let cfg = config(Some(PathBuf::from("/usr/bin/uv")), Some(dir));
        // Chromium gate: hermetic environments stay on the honest defaults.
        assert!(HostWorkerRuntime::from_config(fake_db(root.path()), &cfg, false).is_none());
    }

    #[test]
    fn available_with_everything_present() {
        let root = tempfile::tempdir().expect("tmp");
        let dir = root.path().join("host_worker");
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join("worker.py"), "# gate").expect("write");
        let cfg = config(Some(PathBuf::from("/usr/bin/uv")), Some(dir));
        let rt = HostWorkerRuntime::from_config(fake_db(root.path()), &cfg, true).expect("some");
        assert!(!rt.cancel("no-such-run"), "cancel of unknown run is false");
    }

    #[test]
    fn model_spec_prefers_the_request_model() {
        let root = tempfile::tempdir().expect("tmp");
        let dir = root.path().join("host_worker");
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join("worker.py"), "# gate").expect("write");
        let cfg = config(Some(PathBuf::from("/usr/bin/uv")), Some(dir));
        let rt = HostWorkerRuntime::from_config(fake_db(root.path()), &cfg, true).expect("some");
        let spec = rt.model_spec("fixture-agent");
        assert_eq!(spec["model"], "fixture-agent");
        assert!(spec["base_url"].as_str().expect("url").ends_with("/v1"));
        let fallback = rt.model_spec("  ");
        assert_eq!(fallback["model"], "local-model");
    }
}
