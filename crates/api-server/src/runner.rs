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
    /// M10-02: the RESOLVED provider spec (resolve_provider ran in the
    /// spawn task; a resolution failure force-fails the run there — the
    /// worker never sees an unresolvable model).
    pub model_spec_json: String,
    /// M10-02: the provider id the slot scheduler keyed the permit on.
    pub provider_id: String,
    /// M10-03: the requested structured-output schema, forwarded to
    /// browser-use (None = free-text result).
    pub output_schema: Option<Value>,
    /// M10-03: the requested browser profile — honored instead of a
    /// throwaway id when the create carried one (None = generate).
    pub profile_id: Option<LbapId>,
    /// M13-03 (D10): the composer's per-run Vision choice. `Some` beats
    /// the model-spec `vision` flag; `None` keeps the existing behavior.
    pub use_vision: Option<bool>,
    /// M13-03 (D10): the composer's per-run Independent-Judge choice.
    /// `Some` beats the supervisor's global `LBAP_INDEPENDENT_JUDGE`.
    pub independent_judge: Option<bool>,
    /// M13-03 (D11): workspace-relative paths of the run's attached
    /// files (validated against the workspace store at create time).
    pub attached_files: Vec<String>,
}

/// M10-02: dynamic provider resolution (PSD §3.2 local-first, PSD §3.2
/// vault-sealed remote keys). `LBAP_LLM_PROVIDER` names the provider:
/// `custom` | `lm_studio` | `ollama` | `unsloth` (default: `lm_studio`;
/// a bare `LBAP_LLM_BASE_URL` with no provider named keeps its old
/// meaning — a custom OpenAI-compatible endpoint — so existing
/// deployments are untouched). Returns the provider id (the slot
/// scheduler's concurrency key) and the worker spec JSON. Failures are
/// HONEST and list what is missing — never a fake success.
/// M11-02: resolve the model spec FROM A REGISTRY ROW (the Studio's
/// provider cards) — base URL, dialect and vault bearer come from the
/// row, never from env, so the composer's exact choice runs.
pub async fn resolve_registry_provider(
    row: &storage::ProviderRow,
    secrets: Option<&crate::secrets::SecretsHandle>,
    model: &str,
) -> Result<(String, Value), String> {
    let name = if model.trim().is_empty() {
        row.model_ids
            .first()
            .cloned()
            .unwrap_or_else(|| "local-model".to_string())
    } else {
        model.to_string()
    };
    let api_key = match &row.vault_secret {
        Some(secret) => {
            let handle = secrets.ok_or_else(|| {
                format!(
                    "provider {} needs vault secret {secret:?} but no vault is open",
                    row.id
                )
            })?;
            let vault = handle
                .get_or_open()
                .map_err(|(_, e)| format!("vault unavailable: {}", e.0))?;
            let guard = vault
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let value = guard.get_value(secret).map_err(|e| e.to_string())?;
            String::from_utf8_lossy(&value).to_string()
        }
        None => String::new(),
    };
    let spec = json!({
        "model": name,
        "base_url": row.base_url,
        "api_key": api_key,
        "dialect": row.dialect,
    });
    Ok((row.id.clone(), spec))
}

pub async fn resolve_provider(
    config: &crate::queries::ControlPlaneConfig,
    secrets: Option<&crate::secrets::SecretsHandle>,
    model: &str,
) -> Result<(String, Value), String> {
    let name = if model.trim().is_empty() {
        std::env::var("LBAP_LLM_MODEL").unwrap_or_else(|_| "local-model".to_string())
    } else {
        model.to_string()
    };
    let provider = std::env::var("LBAP_LLM_PROVIDER")
        .ok()
        .filter(|p| !p.trim().is_empty())
        .unwrap_or_else(|| {
            if std::env::var("LBAP_LLM_BASE_URL").is_ok() {
                "custom".to_string()
            } else {
                "lm_studio".to_string()
            }
        });
    let dialect = |env_key: &str, default: &str| {
        let raw = std::env::var(env_key).unwrap_or_else(|_| default.to_string());
        if raw != "openai" && raw != "anthropic" {
            return Err(format!("{env_key} must be openai|anthropic, got {raw:?}"));
        }
        Ok(raw)
    };
    let spec = |base: String, key: String, dia: String| {
        json!({
            "model": name,
            "base_url": base,
            "api_key": key,
            "dialect": dia,
        })
    };
    match provider.as_str() {
        "custom" => {
            let base = std::env::var("LBAP_LLM_BASE_URL")
                .ok()
                .filter(|u| !u.trim().is_empty())
                .ok_or_else(|| "provider 'custom' requires LBAP_LLM_BASE_URL".to_string())?;
            let dia = dialect("LBAP_LLM_DIALECT", "openai")?;
            let key = std::env::var("LBAP_LLM_API_KEY").unwrap_or_default();
            Ok((provider, spec(base, key, dia)))
        }
        "lm_studio" => {
            let dia = dialect("LBAP_LMSTUDIO_DIALECT", "openai")?;
            let base = config.lm_studio_url.clone();
            resolve_via_discovery(
                agent_runtime::ProviderKind::LmStudio,
                &base,
                None,
                &name,
                dia,
                "LM Studio",
            )
            .await
            .map(|s| (provider, s))
        }
        "ollama" => {
            let dia = dialect("LBAP_OLLAMA_DIALECT", "openai")?;
            let base = config.ollama_url.clone();
            resolve_via_discovery(
                agent_runtime::ProviderKind::Ollama,
                &base,
                None,
                &name,
                dia,
                "Ollama",
            )
            .await
            .map(|s| (provider, s))
        }
        "unsloth" => {
            let dia = dialect("LBAP_UNSLOTH_DIALECT", "openai")?;
            let base = std::env::var("LBAP_UNSLOTH_URL")
                .unwrap_or_else(|_| "https://api.unsloth.studio".to_string());
            let loopback = agent_runtime::discovery::validate_loopback_url(&base).is_ok();
            let secret_name = std::env::var("LBAP_UNSLOTH_VAULT_SECRET")
                .unwrap_or_else(|_| "unsloth-api-key".to_string());
            let handle = secrets.ok_or_else(|| {
                "provider 'unsloth' requires the vault: no SecretsHandle on this state".to_string()
            })?;
            // The guard drops at the end of this block — the vault is
            // sync-only state and must never be held across an await.
            let key = {
                let vault = handle
                    .get_or_open()
                    .map_err(|(_, body)| format!("vault unavailable: {}", body.0))?;
                let vault = vault
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                // Resolve by NAME over the metadata list (ids are opaque).
                let meta = vault
                    .list()
                    .map_err(|e| format!("vault list: {e}"))?
                    .into_iter()
                    .find(|m| m.name == secret_name)
                    .ok_or_else(|| {
                        format!(
                            "provider 'unsloth' requires a vault secret named {secret_name:?} (create it via POST /api/v4/vault/secrets {{\"name\":\"{secret_name}\",\"kind\":\"credential\",\"value\":\"sk-unsloth-...\"}})"
                        )
                    })?;
                let value = vault
                    .get_value(&meta.id)
                    .map_err(|e| format!("vault read {secret_name:?}: {e}"))?;
                String::from_utf8_lossy(&value).trim().to_string()
            };
            if loopback {
                // Local Unsloth Studio: discovery lists its real models.
                return resolve_via_discovery(
                    agent_runtime::ProviderKind::UnslothStudio,
                    &base,
                    Some(&key),
                    &name,
                    dia,
                    "Unsloth Studio",
                )
                .await
                .map(|s| (provider, s));
            }
            // Remote Unsloth (api.unsloth.studio): discovery is
            // deliberately loopback-only (ADR-014); the requested model
            // name rides as-is, the vault-sealed key is the Bearer, and
            // the traffic crosses the egress policy gateway.
            Ok((provider, spec(base, key, dia)))
        }
        other => Err(format!(
            "LBAP_LLM_PROVIDER must be custom|lm_studio|ollama|unsloth, got {other:?}"
        )),
    }
}

/// M10-02: discovery-backed resolution for the LOCAL providers — the
/// model is picked against what the server REALLY serves (requested id
/// first, else the first discovered model); a dead server or an empty
/// list is an honest resolution failure, never a stale env guess.
#[allow(clippy::too_many_arguments)]
async fn resolve_via_discovery(
    kind: agent_runtime::ProviderKind,
    base: &str,
    bearer: Option<&str>,
    requested: &str,
    dialect: String,
    label: &str,
) -> Result<Value, String> {
    let models = agent_runtime::discovery::discover(kind, base, bearer)
        .await
        .map_err(|e| format!("{label} discovery at {base} failed: {e}"))?;
    let picked = models
        .iter()
        .find(|m| m.model_id == requested)
        .or_else(|| models.first())
        .ok_or_else(|| {
            format!(
                "{label} at {base} serves no models (asked for {requested:?}); load one or pick another provider"
            )
        })?;
    let resolved = agent_runtime::discovery::resolve_spec(
        picked,
        base,
        agent_runtime::discovery::Dialect::parse(&dialect),
    );
    Ok(resolved.to_worker_json())
}

/// One driveable worker: the child leads its own process group (same
/// discipline as Chromium), so cancel is a group kill by pgid.
pub struct HostWorkerRuntime {
    db: Arc<storage::Db>,
    worker_dir: PathBuf,
    uv: PathBuf,
    children: Mutex<HashMap<String, u32>>,
}

/// M10-01: the audited sandbox plan for the untrusted WORKER plane.
/// The plan applies UNCONDITIONALLY (scrubbed env, HOME/TMPDIR pinned
/// into the run workspace, tier by helpers); the per-session egress
/// proxy rides along when the control plane enables it. The forbidden
/// set deliberately omits the operator `$HOME`: the python checkout may
/// legitimately live there (read-only RUNTIME, like /usr — bound ro in
/// the bwrap tier), while the worker's ENVIRONMENT still never sees the
/// real home (the plan pins `HOME` to the workspace) and the chromium
/// profile + keyring sockets stay forbidden.
#[allow(clippy::too_many_arguments)]
fn worker_launch_plan(
    workspace: &std::path::Path,
    python: &std::path::Path,
    worker_script: &std::path::Path,
    runtime_root: &std::path::Path,
    ipc_token_file: &std::path::Path,
    egress_proxy: Option<String>,
    session_env: std::collections::BTreeMap<String, String>,
) -> Result<policy_security::ReplSandboxPlan, String> {
    let forbidden = policy_security::ForbiddenSet {
        home: None,
        chromium_profile: None,
        keyring_sockets: policy_security::ForbiddenSet::from_env(None).keyring_sockets,
    };
    let spec = policy_security::ReplSpec {
        python: python.to_path_buf(),
        worker_script: worker_script.to_path_buf(),
        workspace: workspace.to_path_buf(),
        ipc_token_file: Some(ipc_token_file.to_path_buf()),
        egress_proxy,
        // M10-07: the generated launcher calls main() mode-less — the
        // supervisor must select the serve mode explicitly or the worker
        // exits with "no mode selected" and the run hangs queued.
        extra_args: vec!["--serve".to_string()],
        session_env,
        runtime_root: Some(runtime_root.to_path_buf()),
    };
    policy_security::build_repl_plan(&spec, &forbidden)
        .map_err(|errors| format!("worker sandbox plan refused: {}", errors.join("; ")))
}

/// The in-workspace launcher the plan execs: `-I` isolation strips
/// PYTHONPATH, so the worker package root is bootstrapped by the script
/// itself before importing `host_worker.worker` (module semantics —
/// relative imports — are preserved).
fn write_worker_launcher(
    workspace: &std::path::Path,
    python_root: &std::path::Path,
) -> Result<PathBuf, String> {
    let path = workspace.join("worker_launch.py");
    let script = format!(
        "# generated by the lbap supervisor (M10-01): sandboxed worker entry\n\
         import sys\n\
         sys.path.insert(0, {python_root:?})\n\
         from host_worker.worker import main\n\n\
         raise SystemExit(main())\n",
        python_root = python_root.display().to_string(),
    );
    std::fs::write(&path, script).map_err(|e| format!("worker launcher: {e}"))?;
    Ok(path)
}

/// Copy a directory tree (skills) into the run workspace — the worker
/// sees only the skills ITS run asked for, and no env value carries a
/// host path past the plan audit.
fn copy_dir_recursive(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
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

    /// M13-02 (D22): kill EVERY tracked worker process group — the
    /// desktop shell calls this on quit so no Python worker outlives the
    /// app (each child leads its own process group, so
    /// `kill_process_group` covers the whole tree, `taskkill /F /T` on
    /// Windows). Returns the number of trees signalled.
    #[must_use]
    pub fn kill_all_children(&self) -> usize {
        let pgids: Vec<u32> = {
            let map = self
                .children
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.values().copied().collect()
        };
        let killed = pgids
            .iter()
            .filter(|pgid| browser_runtime::supervisor::kill_process_group(**pgid))
            .count();
        if killed > 0 {
            self.children
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
        }
        killed
    }

    /// The worker module dir (the python checkout root is its parent —
    /// `host_worker.worker` resolves from there).
    fn python_root(&self) -> Result<PathBuf, String> {
        self.worker_dir
            .parent()
            .map(|p| p.to_path_buf())
            .ok_or_else(|| format!("worker_dir {} has no parent", self.worker_dir.display()))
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
        // M10-02: callers that did not pre-resolve (the step/task
        // runners) get dynamic provider resolution here; a failure
        // force-fails the run honestly instead of hanging queued.
        let (model_spec_json, _provider_id) = if req.model_spec_json.is_empty() {
            match resolve_provider(&state.config, Some(&state.secrets), &req.model).await {
                Ok((pid, spec)) => (spec.to_string(), pid),
                Err(what) => {
                    let _ = force_fail(
                        &self.db,
                        req.run_id,
                        &format!("provider resolution failed: {what}"),
                    );
                    return Err(what);
                }
            }
        } else {
            (req.model_spec_json.clone(), req.provider_id.clone())
        };
        // 1. Browser: the session's live tree, or a managed headless one.
        let cdp_http = self
            .ensure_session_browser(&state, req.session_id, req.profile_id)
            .await?;
        // 2. Session IPC: socket + one-time token under the run dir.
        let session_dir = state.config.data_root.join("worker-runs").join(&run_id_s);
        // M10-07: bind the IPC socket in the user's runtime dir whenever
        // the run-dir path would exceed the OS 107-byte socket limit (a
        // deep LBAP_DATA_DIR otherwise kills the drive before run_start —
        // the run hangs `created` with no honest event). The workspace
        // keeps the token file; the socket dir is short, private, and NOT
        // under the sandbox tiers' private /tmp, so the worker connects.
        // The bound name is <run-id>.sock (bind_with_socket_dir derives it
        // from the run-dir file name) — measure THAT path, not ipc.sock.
        let candidate = session_dir.join("ipc.sock");
        let socket_dir = if candidate.as_os_str().len() + 33 < 108 {
            session_dir.clone()
        } else {
            let base = std::env::var_os("XDG_RUNTIME_DIR")
                .map(std::path::PathBuf::from)
                .or_else(|| {
                    std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".lbap-ipc"))
                })
                .unwrap_or_else(|| session_dir.clone());
            base.join("lbap-ipc")
        };
        let server = SessionIpcServer::bind_with_socket_dir(&session_dir, &socket_dir)
            .map_err(|e| e.to_string())?;
        // ADR-057: the worker's stderr is durable diagnostics — a file
        // next to the socket, not a lost pipe (M7-02b debugging paid
        // for this three times over).
        let worker_log = std::fs::File::create(session_dir.join("worker.log"))
            .map_err(|e| format!("worker log: {e}"))?;
        let worker_log_err = worker_log
            .try_clone()
            .map_err(|e| format!("worker log clone: {e}"))?;
        // The worker's STARTUP verdicts (self-check, env contract, token)
        // are JSON on STDOUT — a null stdout loses them forever and a
        // stalled run has no diagnostics. Route stdout into the same
        // durable log (ADR-057).
        let worker_log_out = worker_log_err
            .try_clone()
            .map_err(|e| format!("worker log clone: {e}"))?;
        let mut handler = PinnedRunHandler::new(Arc::clone(&self.db), run_id_s.clone());
        // 3. Follow-up queue: caller-supplied follow-ups FIRST, then the
        //    session's pending QueueStore messages are DRAINED into the
        //    same channel (M10-03: follow-ups sent while no worker was
        //    live finally reach the agent's add_new_task continuation),
        //    then channel close -> bye.
        let (task_tx, task_rx) = tokio::sync::mpsc::channel::<(String, Option<String>)>(8);
        for fu in followups {
            task_tx
                .send(fu)
                .await
                .map_err(|_| "follow-up queue closed".to_string())?;
        }
        loop {
            let claimed = storage::QueueStore::claim_next(&self.db, req.session_id, None)
                .map_err(|e| e.to_string())?;
            let Some(message) = claimed else { break };
            let text = message.text.clone();
            storage::QueueStore::consume(&self.db, message.id).map_err(|e| e.to_string())?;
            task_tx
                .send((text, None))
                .await
                .map_err(|_| "follow-up queue closed".to_string())?;
        }
        drop(task_tx);
        // 4. Spawn the worker process INSIDE the audited sandbox plan
        //    (M10-01: scrubbed env, HOME/TMPDIR pinned to the run
        //    workspace, tier by helpers; the egress proxy rides along
        //    when `LBAP_EGRESS_PROXY` enables the policy gateway).
        let python_root = self.python_root()?;
        let venv_python = self.worker_dir.join(".venv/bin/python");
        {
            // Self-heal EVERY run: `uv sync --frozen` is idempotent and
            // no-ops in ~1s when the venv already matches the lock. The
            // old is_file() gate skipped a STALE venv (interpreter present,
            // wrong locked versions) and the worker's version self-check
            // then killed the run with no LLM call ever made (M11 audit
            // finding — the silent run-stall flake).
            let out = tokio::process::Command::new(&self.uv)
                .args(["sync", "--frozen"])
                .current_dir(&self.worker_dir)
                .output()
                .await
                .map_err(|e| format!("uv sync spawn: {e}"))?;
            if !out.status.success() {
                return Err(format!(
                    "uv sync --frozen failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
        }
        if !venv_python.is_file() {
            return Err(format!(
                "worker venv python missing after uv sync: {}",
                venv_python.display()
            ));
        }
        let launcher = write_worker_launcher(&session_dir, &python_root)?;
        // Skills the run asked for are COPIED into the workspace — the
        // worker sees only its own skills, and no env value references a
        // host path (the plan audit refuses those).
        let mut session_env = std::collections::BTreeMap::new();
        session_env.insert(
            "LBAP_IPC_SOCKET".to_string(),
            server.socket_path().display().to_string(),
        );
        session_env.insert(
            "LBAP_IPC_TOKEN_FILE".to_string(),
            server.token_file_path().display().to_string(),
        );
        session_env.insert("LBAP_SESSION_CDP_URL".to_string(), cdp_http.clone());
        // M11-02: the run workspace IS the worker's HOME — naming it
        // explicitly lets the agent (and the fixture) write outputs into
        // a directory the server later syncs into the session workspace.
        session_env.insert(
            "LBAP_WORKSPACE_DIR".to_string(),
            session_dir.display().to_string(),
        );
        // M10-07: browser-harness builds its runtime socket under
        // $BH_RUNTIME_DIR — under the default XDG path that socket exceeds
        // the OS 107-byte limit inside the long per-run workspace and the
        // harness never starts (the agent then finishes without any browser
        // helper). A short per-boot dir is private tmpfs inside every
        // sandbox tier (unshare and bwrap both shadow /tmp); socket names
        // carry a random suffix so concurrent runs do not collide.
        session_env.insert("BH_RUNTIME_DIR".to_string(), "/tmp/bh-lbap".to_string());
        session_env.insert("LBAP_MODEL_SPEC_JSON".to_string(), model_spec_json);
        session_env.insert("LBAP_RUN_TASK".to_string(), req.task.clone());
        session_env.insert("LBAP_WORKER_KEEP_ALIVE".to_string(), "1".to_string());
        session_env.insert("UV_FROZEN".to_string(), "1".to_string());
        session_env.insert("ANONYMIZED_TELEMETRY".to_string(), "false".to_string());
        session_env.insert("BROWSER_USE_NO_UPDATE_CHECK".to_string(), "1".to_string());
        session_env.insert("NO_COLOR".to_string(), "1".to_string());
        if let Some(schema) = &req.output_schema {
            // M10-03: the requested structured output rides to the worker
            // (browser-use output_model_schema; the final result comes
            // back as its serialized JSON → run.structured_output).
            session_env.insert("LBAP_RUN_OUTPUT_SCHEMA".to_string(), schema.to_string());
        }
        if !req.skills.is_empty() {
            let skills_dir = session_dir.join("skills");
            std::fs::create_dir_all(&skills_dir).map_err(|e| format!("skills dir: {e}"))?;
            let src = state.config.data_root.join("skills");
            for name in &req.skills {
                let from = src.join(name);
                let to = skills_dir.join(name);
                if from.is_dir() {
                    copy_dir_recursive(&from, &to).map_err(|e| format!("skills copy: {e}"))?;
                } else if from.is_file() {
                    std::fs::copy(&from, &to).map_err(|e| format!("skills copy: {e}"))?;
                }
            }
            session_env.insert("LBAP_SKILLS".to_string(), req.skills.join(","));
            session_env.insert(
                "LBAP_SKILLS_DIR".to_string(),
                skills_dir.display().to_string(),
            );
        }
        if let Some(key) = &req.idempotency_key {
            session_env.insert("LBAP_RUN_IDEMPOTENCY_KEY".to_string(), key.clone());
        }
        // M13-03 (D10): the per-run `independentJudge` override wins;
        // absent → the supervisor's global env passthrough keeps its
        // existing meaning (M7-02).
        match req.independent_judge {
            Some(judge) => {
                session_env.insert(
                    "LBAP_INDEPENDENT_JUDGE".to_string(),
                    if judge { "1" } else { "0" }.to_string(),
                );
            }
            None => {
                if let Ok(v) = std::env::var("LBAP_INDEPENDENT_JUDGE") {
                    session_env.insert("LBAP_INDEPENDENT_JUDGE".to_string(), v);
                }
            }
        }
        if let Ok(v) = std::env::var("LBAP_JUDGE_SPEC_JSON") {
            session_env.insert("LBAP_JUDGE_SPEC_JSON".to_string(), v);
        }
        // M13-03 (D10): the per-run `useVision` choice — the worker's
        // `_resolve_use_vision` honors it over the model-spec flag.
        if let Some(vision) = req.use_vision {
            session_env.insert(
                "LBAP_USE_VISION".to_string(),
                if vision { "1" } else { "0" }.to_string(),
            );
        }
        // M13-03 (D11): the resolved workspace-relative attachment paths.
        if !req.attached_files.is_empty() {
            if let Ok(doc) = serde_json::to_string(&req.attached_files) {
                session_env.insert("LBAP_ATTACHED_FILES_JSON".to_string(), doc);
            }
        }
        // Split-plane egress: the WORKER's python traffic crosses the
        // same policy gateway class as the browser's (its own proxy on
        // its own ephemeral port; stopped when the run ends).
        let egress_handle = if state.config.egress_proxy_enabled {
            let routes = policy_security::default_inference_routes(
                &state.config.lm_studio_url,
                &state.config.ollama_url,
                "http://127.0.0.1:8000",
            );
            match policy_security::spawn_egress_proxy(
                policy_security::SessionNetPolicy::default(),
                routes,
            )
            .await
            {
                Ok(handle) => Some(handle),
                Err(e) => return Err(format!("egress gateway spawn failed: {e}")),
            }
        } else {
            None
        };
        let egress_url = egress_handle.as_ref().map(|h| format!("http://{}", h.addr));
        let plan = worker_launch_plan(
            &session_dir,
            &venv_python,
            &launcher,
            &python_root,
            server.token_file_path(),
            egress_url,
            session_env,
        )?;
        let mut cmd = tokio::process::Command::new(&plan.argv[0]);
        cmd.args(&plan.argv[1..])
            .current_dir(&plan.workspace)
            // The plan's env IS the contract: nothing else leaks through.
            .env_clear()
            .envs(&plan.env)
            .stdin(Stdio::null())
            .stdout(Stdio::from(worker_log_out))
            .stderr(worker_log_err)
            .kill_on_drop(true);
        // Group leadership is per-OS: POSIX process_group(0), Windows
        // CREATE_NEW_PROCESS_GROUP (teardown goes through taskkill /F /T
        // via supervisor::kill_process_group on both).
        #[cfg(unix)]
        cmd.process_group(0);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
            cmd.creation_flags(CREATE_NEW_PROCESS_GROUP);
        }
        let mut child = cmd.spawn().map_err(|e| format!("worker spawn: {e}"))?;
        // The child LEADS its group (POSIX process_group(0) /
        // Windows CREATE_NEW_PROCESS_GROUP): pid == pgid.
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
        // M10-01: the worker plane's egress gateway dies with the run —
        // no listener outlives its session.
        if let Some(handle) = egress_handle {
            handle.stop().await;
        }
        let outcome = served.map_err(|e| e.to_string())?;
        // M11-02: mirror the run workspace into the session workspace
        // (Files pane / archive.zip) — even on a polite client exit the
        // agent may have written outputs worth surfacing.
        {
            let dir = state
                .config
                .data_root
                .join("worker-runs")
                .join(req.run_id.to_string());
            if dir.is_dir() {
                let _ = crate::v4b::sync_run_workspace_to_session(&state, req.session_id, &dir);
            }
        }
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
        requested_profile: Option<LbapId>,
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
        self.launch_managed_browser(state, session_id, requested_profile)
            .await
    }

    async fn launch_managed_browser(
        &self,
        state: &Arc<ControlPlaneState>,
        session_id: LbapId,
        requested_profile: Option<LbapId>,
    ) -> Result<String, String> {
        let Some(executable) = state.browser_rt.executable.clone() else {
            return Err(
                "no chromium executable resolved; cannot launch a browser for the run".into(),
            );
        };
        let supervisor = Arc::clone(&state.browser_rt.supervisor);
        // M10-03: honor the requested profileId — a throwaway id is
        // generated ONLY when the create did not bind one.
        let profile_id = requested_profile.unwrap_or_else(LbapId::generate);
        let lease = Arc::new(Mutex::new(ProfileLease::new(profile_id)));
        lease
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .acquire(session_id)
            .map_err(|e| format!("profile lease: {e}"))?;
        let mut opts = v4b::launch_options(state.config.sandbox_mode)?;
        // M10-01 (ADR-034): the runner-launched tree gets the same
        // split-plane egress gateway as the browsers handler — spawned
        // BEFORE the browser so Chromium is born with --proxy-server
        // already set; a spawn failure is an honest error (no
        // unsandboxed browsing fallback). The handle is registered in
        // browser_rt.egress so the session stop path reaps it.
        if state.config.egress_proxy_enabled {
            let policy = policy_security::SessionNetPolicy::default();
            let routes = policy_security::default_inference_routes(
                &state.config.lm_studio_url,
                &state.config.ollama_url,
                "http://127.0.0.1:8000",
            );
            let handle = policy_security::spawn_egress_proxy(policy, routes)
                .await
                .map_err(|e| format!("egress gateway spawn failed (egress_proxy_enabled): {e}"))?;
            opts.proxy_url = Some(format!("http://{}", handle.addr));
            state
                .browser_rt
                .egress
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(session_id, handle);
        }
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
        // Browser-wide ws for the HAR collector (moved into the live slot
        // below — clone before that).
        let har_ws_url = cdp_url.clone();
        // M7-02b (ADR-058): the runner-launched tree gets the same
        // viewer attach (its gateway is the HAR capture seam) — failure
        // is honest and non-fatal: the browser still runs, worker
        // drives CDP directly, only the live URL stays null.
        // M7-03 (ADR-059): subscribe the recorder BEFORE the move; the
        // handle escapes the attach arm and keys into the live slot
        // right after the insert.
        let mut recording_handle = None;
        let (viewer, viewer_state, live_url, _gateway_for_har) =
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
        // M10-07: the HAR collector rides the BROWSER-level ws (see
        // start_har_capture) — sibling tabs included.
        state
            .browser_rt
            .start_har_capture(session_id, har_ws_url)
            .await;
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
                    model_spec_json: String::new(),
                    provider_id: "test".to_string(),
                    output_schema: None,
                    profile_id: None,
                    use_vision: None,
                    independent_judge: None,
                    attached_files: Vec::new(),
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
                    model_spec_json: String::new(),
                    provider_id: "test".to_string(),
                    output_schema: None,
                    profile_id: None,
                    use_vision: None,
                    independent_judge: None,
                    attached_files: Vec::new(),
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

    #[tokio::test]
    async fn resolve_provider_contract() {
        // ONE test fn so the process-global provider env mutations stay
        // sequential (parallel tests must not race these vars).
        let root = tempfile::tempdir().expect("tmp");
        let dir = root.path().join("host_worker");
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join("worker.py"), "# gate").expect("write");
        let cfg = config(Some(PathBuf::from("/usr/bin/uv")), Some(dir));
        let mut cfg = cfg;
        cfg.lm_studio_url = "http://127.0.0.1:1234".to_string();
        cfg.ollama_url = "http://127.0.0.1:11434".to_string();

        // Back-compat: a bare LBAP_LLM_BASE_URL with no provider named
        // keeps its old meaning (custom OpenAI-compatible endpoint).
        std::env::set_var("LBAP_LLM_BASE_URL", "http://127.0.0.1:8919/v1");
        std::env::remove_var("LBAP_LLM_PROVIDER");
        let (pid, spec) = resolve_provider(&cfg, None, "fixture-agent")
            .await
            .expect("custom");
        assert_eq!(pid, "custom");
        assert_eq!(spec["base_url"], "http://127.0.0.1:8919/v1");
        assert_eq!(spec["dialect"], "openai");

        // An explicit provider name wins; an unknown one is refused with
        // the full legal set (honest, not silent).
        std::env::set_var("LBAP_LLM_PROVIDER", "wat");
        let refused = resolve_provider(&cfg, None, "m")
            .await
            .expect_err("refused");
        assert!(
            refused.contains("custom|lm_studio|ollama|unsloth"),
            "{refused}"
        );
        std::env::set_var("LBAP_LLM_PROVIDER", "custom");
        std::env::set_var("LBAP_LLM_DIALECT", "bogus");
        let bad_dialect = resolve_provider(&cfg, None, "m")
            .await
            .expect_err("dialect");
        assert!(bad_dialect.contains("openai|anthropic"), "{bad_dialect}");
        std::env::set_var("LBAP_LLM_DIALECT", "anthropic");
        let (pid, spec) = resolve_provider(&cfg, None, "remote-model")
            .await
            .expect("custom anth");
        assert_eq!(pid, "custom");
        assert_eq!(spec["dialect"], "anthropic");

        // Unsloth WITHOUT the vault secret: the honest error names the
        // missing piece and the exact create command — never a fake spec.
        std::env::set_var("LBAP_LLM_PROVIDER", "unsloth");
        std::env::remove_var("LBAP_LLM_BASE_URL");
        std::env::remove_var("LBAP_LLM_DIALECT");
        let missing = resolve_provider(&cfg, None, "qwen3")
            .await
            .expect_err("no secrets handle");
        assert!(missing.contains("vault"), "{missing}");

        // Local-first default with NOTHING configured: lm_studio is the
        // provider and a dead server is an honest discovery failure.
        std::env::remove_var("LBAP_LLM_PROVIDER");
        let dead = resolve_provider(&cfg, None, "qwen3")
            .await
            .expect_err("dead lm studio");
        assert!(dead.contains("discovery"), "{dead}");
        std::env::remove_var("LBAP_LLM_BASE_URL");
    }

    // ------------------------------------------------- M10-01 sandbox

    #[test]
    fn worker_launch_plan_pins_home_and_scrubs_env() {
        let root = tempfile::tempdir().expect("tmp");
        let workspace = root.path().join("worker-runs").join("run-1");
        std::fs::create_dir_all(&workspace).expect("ws");
        let python = root.path().join("host_worker/.venv/bin/python");
        let mut session_env = std::collections::BTreeMap::new();
        session_env.insert("LBAP_RUN_TASK".to_string(), "do the thing".to_string());
        session_env.insert(
            "LBAP_SESSION_CDP_URL".to_string(),
            "http://127.0.0.1:9223".to_string(),
        );
        let plan = worker_launch_plan(
            &workspace,
            &python,
            &workspace.join("worker_launch.py"),
            root.path(),
            &workspace.join("ipc.token"),
            Some("http://127.0.0.1:39441".to_string()),
            session_env,
        )
        .expect("audited plan");
        // HOME pinned to the workspace, never the operator's.
        assert_eq!(
            plan.env.get("HOME").expect("HOME"),
            &workspace.display().to_string()
        );
        assert_eq!(
            plan.env.get("TMPDIR").expect("TMPDIR"),
            &workspace.join("tmp").display().to_string()
        );
        // The egress split-plane rides in the derived env.
        assert_eq!(
            plan.env.get("HTTP_PROXY").expect("HTTP_PROXY"),
            "http://127.0.0.1:39441"
        );
        assert_eq!(
            plan.env.get("ALL_PROXY").expect("ALL_PROXY"),
            "http://127.0.0.1:39441"
        );
        // Session env merged in (audited keys pass).
        assert_eq!(plan.env.get("LBAP_RUN_TASK").expect("task"), "do the thing");
        // The identity-socket scrub holds: no SSH agent, and nothing but
        // the allowlisted PATH (which may legitimately reference the
        // operator home's bin dirs) references the real home.
        assert!(!plan.env.contains_key("SSH_AUTH_SOCK"));
        let real_home = std::env::var("HOME").unwrap_or_default();
        if !real_home.is_empty() {
            for (k, v) in &plan.env {
                if k != "PATH" {
                    assert!(!v.contains(&real_home), "{k} leaks the real home: {v}");
                }
            }
        }
        // The tier is honest about what the host can enforce.
        let tier = format!("{:?}", plan.tier);
        assert!(
            tier.contains("EnvHardened") || tier.contains("Userns") || tier.contains("Bubblewrap")
        );
        // The runtime root is bound read-only in the gold tier.
        if matches!(plan.tier, policy_security::ReplTier::Bubblewrap) {
            let argv = plan.argv.join(" ");
            assert!(
                argv.contains("--ro-bind"),
                "gold tier must bind the runtime root"
            );
        }
    }

    #[test]
    fn worker_launch_plan_refuses_plan_owned_overrides() {
        let root = tempfile::tempdir().expect("tmp");
        let workspace = root.path().join("ws");
        std::fs::create_dir_all(&workspace).expect("ws");
        let mut session_env = std::collections::BTreeMap::new();
        // A caller trying to point the worker at the REAL home (or a
        // non-loopback proxy) is refused, not silently applied.
        session_env.insert("HOME".to_string(), "/home/operator".to_string());
        let refused = worker_launch_plan(
            &workspace,
            &PathBuf::from("python3"),
            &workspace.join("worker_launch.py"),
            root.path(),
            &workspace.join("ipc.token"),
            Some("http://10.0.0.1:8080".to_string()),
            session_env,
        )
        .expect_err("plan must refuse");
        assert!(refused.contains("plan-owned"), "{refused}");
        let refused2 = worker_launch_plan(
            &workspace,
            &PathBuf::from("python3"),
            &workspace.join("worker_launch.py"),
            root.path(),
            &workspace.join("ipc.token"),
            Some("http://10.0.0.1:8080".to_string()),
            Default::default(),
        )
        .expect_err("non-loopback proxy must refuse");
        assert!(refused2.contains("loopback"), "{refused2}");
    }
}
