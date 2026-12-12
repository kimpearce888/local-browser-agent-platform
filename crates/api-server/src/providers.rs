//! M11-02: the Studio provider registry surface + the local API key
//! endpoints + the session timeline. Multi-provider model sources
//! resolved per-run WITHOUT env restarts, a REAL qualification probe
//! per provider, and the locally-scoped `X-Browser-Use-API-Key` for
//! SDK/CLI/MCP quick access.

use axum::{
    extract::{Path as AxumPath, State},
    http::StatusCode,
    Json,
};
use serde_json::{json, Value};
use std::sync::Arc;

use crate::queries::ControlPlaneState;
use crate::v4::{ok, ApiResult};
use storage::{LocalConfig, ProviderRegistry, ProviderRow};

pub const LOCAL_API_KEY_CONFIG: &str = "local_api_key";

fn provider_json(p: &ProviderRow) -> Value {
    json!({
        "id": p.id,
        "name": p.name,
        "kind": p.kind,
        "baseUrl": p.base_url,
        "dialect": p.dialect,
        "models": p.model_ids,
        "vaultSecret": p.vault_secret,
        "qualifiedAt": p.qualified_at,
        "qualification": serde_json::from_str::<Value>(&p.qualification)
            .unwrap_or_else(|_| json!({})),
        "createdAt": p.created_at,
        "updatedAt": p.updated_at,
    })
}

/// GET /api/v1/providers — the registry the model dropdown reads.
pub async fn list_providers(State(state): State<Arc<ControlPlaneState>>) -> ApiResult {
    let rows = ProviderRegistry::list(&state.db).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
    })?;
    let items: Vec<Value> = rows.iter().map(provider_json).collect();
    ok(json!({"providers": items, "total": items.len()}))
}

/// POST /api/v1/providers — upsert by id (the Studio sends a stable id
/// per card: `lm-studio`, `unsloth-studio`, `ollama`, or a user slug).
pub async fn upsert_provider(
    State(state): State<Arc<ControlPlaneState>>,
    Json(body): Json<Value>,
) -> ApiResult {
    let id = body
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| crate::v4::bad_request_pub("id is required"))?;
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(id)
        .to_string();
    let kind = body
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("custom")
        .to_string();
    let base_url = body
        .get("baseUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim_end_matches('/')
        .to_string();
    let dialect = body
        .get("dialect")
        .and_then(Value::as_str)
        .unwrap_or("openai")
        .to_string();
    if dialect != "openai" && dialect != "anthropic" {
        return Err(crate::v4::bad_request_pub(
            "dialect must be openai or anthropic",
        ));
    }
    let model_ids: Vec<String> = body
        .get("models")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|m| m.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let vault_secret = body
        .get("vaultSecret")
        .and_then(Value::as_str)
        .map(str::to_string);
    let row = ProviderRegistry::upsert(
        &state.db,
        &storage::NewProvider {
            id,
            name: &name,
            kind: &kind,
            base_url: &base_url,
            dialect: &dialect,
            model_ids: &model_ids,
            vault_secret: vault_secret.as_deref(),
        },
    )
    .map_err(crate::v4::err)?;
    ok(provider_json(&row))
}

/// DELETE /api/v1/providers/{id}
pub async fn delete_provider(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult {
    let deleted = ProviderRegistry::delete(&state.db, &id).map_err(crate::v4::err)?;
    if !deleted {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({"error": format!("provider {id} not found")})),
        ));
    }
    ok(json!({"deleted": true, "id": id}))
}

/// POST /api/v1/providers/{id}/qualify — REAL probe: list the served
/// models (OpenAI dialect) or hit the messages endpoint (Anthropic),
/// persist the honest outcome, and update the row's model ids.
pub async fn qualify_provider(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult {
    let row = ProviderRegistry::get(&state.db, &id)
        .map_err(crate::v4::err)?
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(json!({"error": format!("provider {id} not found")})),
            )
        })?;
    let started = std::time::Instant::now();
    let outcome = probe_provider(&state, &row).await;
    let latency_ms = started.elapsed().as_millis() as u64;
    let now = chrono::Utc::now().to_rfc3339();
    let (qualification, model_ids) = match &outcome {
        Ok(models) => (
            json!({
                "reachable": true,
                "models": models,
                "latencyMs": latency_ms,
                "probedAt": now,
            }),
            models.clone(),
        ),
        Err(e) => (
            json!({
                "reachable": false,
                "error": e,
                "latencyMs": latency_ms,
                "probedAt": now,
            }),
            Vec::new(),
        ),
    };
    // M13-03 (D19): the REAL capability suite — when the host can run
    // the worker env, `host_worker.qualification` probes chat, tool
    // calling, Python REPL, vision, structured output and context for
    // the provider's model; the full matrix is persisted WITH the
    // qualification. Without a runnable worker env the fast probe above
    // stays the honest answer (`capabilitySuite: false` + reason).
    let mut qualification = qualification;
    if outcome.is_ok() && row.dialect != "anthropic" {
        if let Some(record) = run_capability_suite(&state, &row).await {
            qualification["capabilitySuite"] = json!(true);
            qualification["capabilities"] = record;
        } else {
            qualification["capabilitySuite"] = json!(false);
            qualification["capabilitySuiteReason"] =
                json!("worker runtime not available on this host (uv / worker checkout)");
        }
    } else if row.dialect == "anthropic" {
        qualification["capabilitySuite"] = json!(false);
        qualification["capabilitySuiteReason"] =
            json!("capability suite probes OpenAI-dialect endpoints only");
    }
    ProviderRegistry::record_qualification(
        &state.db,
        &id,
        &now,
        &qualification.to_string(),
        &model_ids,
    )
    .map_err(crate::v4::err)?;
    let row = ProviderRegistry::get(&state.db, &id)
        .map_err(crate::v4::err)?
        .ok_or_else(|| (StatusCode::NOT_FOUND, Json(json!({"error": "gone"}))))?;
    ok(provider_json(&row))
}

/// The live probe behind `qualify`: models list (openai dialect) or a
/// minimal messages call (anthropic). Vault bearers ride as Bearer.
async fn probe_provider(
    state: &ControlPlaneState,
    row: &ProviderRow,
) -> Result<Vec<String>, String> {
    if row.base_url.is_empty() {
        return Err("baseUrl is empty — configure the endpoint first".into());
    }
    let client = reqwest::Client::new();
    let mut req = if row.dialect == "anthropic" {
        client
            .post(format!("{}/v1/messages", row.base_url))
            .header("anthropic-version", "2023-06-01")
            .json(&json!({
                "model": "probe",
                "max_tokens": 1,
                "messages": [{"role": "user", "content": "ping"}]
            }))
    } else {
        // OpenAI base-URL convention: the base already carries /v1 when
        // the operator registered it that way — append only what's missing.
        let models_url = if row.base_url.ends_with("/v1") {
            format!("{}/models", row.base_url)
        } else if row.base_url.ends_with("/v1/") {
            format!("{}/models", row.base_url.trim_end_matches('/'))
        } else {
            format!("{}/v1/models", row.base_url)
        };
        client.get(models_url)
    };
    if let Some(secret) = &row.vault_secret {
        // The BYOK bearer lives in the vault — resolve by NAME at probe
        // time; the row never stores the secret itself.
        let vault = state.secrets.get_or_open().map_err(|(_, e)| {
            e.0.as_str()
                .map(String::from)
                .unwrap_or_else(|| "vault unavailable".to_string())
        })?;
        let guard = vault
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let value = guard.get_value(secret).map_err(|e| e.to_string())?;
        let key = String::from_utf8_lossy(&value).to_string();
        req = req.bearer_auth(key);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("probe request failed: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("probe returned HTTP {status}"));
    }
    if row.dialect == "anthropic" {
        // A 200 on the minimal messages call is the qualification.
        return Ok(Vec::new());
    }
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("probe response parse: {e}"))?;
    let ids: Vec<String> = body["data"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m["id"].as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    Ok(ids)
}

/// M13-03 (D19): run the REAL capability qualification suite
/// (`python -m host_worker.qualification`) against the provider's
/// endpoint via the worker env, returning the parsed capability record.
/// `None` when the host cannot run the suite (no uv / no worker
/// checkout / no model to probe) — the caller then reports the honest
/// `capabilitySuite: false` fallback instead of pretending.
async fn run_capability_suite(state: &ControlPlaneState, row: &ProviderRow) -> Option<Value> {
    let worker_dir = state.config.worker_dir.clone()?;
    if !worker_dir.join("qualification.py").is_file() {
        return None;
    }
    let python_root = worker_dir.parent()?.to_path_buf();
    // Suite probe target: the first registered model id (the suite
    // probes ONE model endpoint).
    let model = row.model_ids.first().cloned()?;
    let spec = json!({
        "model": model,
        "base_url": row.base_url,
        "dialect": row.dialect,
    });
    // uv resolves the interpreter + module path (cwd = the python
    // checkout root, where `host_worker` is importable); `--no-sync`
    // keeps the probe FAST — the suite is stdlib-only (urllib), it
    // never needs the locked browser-use env. The injected config uv
    // (worker setup path) wins; the provisioner's locator is fallback.
    let uv = state.config.uv.clone().or_else(crate::runtime::locate_uv)?;
    let out_path = state
        .config
        .data_root
        .join("qualification")
        .join(format!("{}.json", row.id));
    let _ = std::fs::create_dir_all(out_path.parent()?);
    let mut cmd = tokio::process::Command::new(&uv);
    cmd.args([
        "run",
        "--no-sync",
        "--directory",
        &python_root.display().to_string(),
        "python",
        "-m",
        "host_worker.qualification",
        "--spec",
        &spec.to_string(),
        "--out",
        &out_path.display().to_string(),
        "--timeout",
        "8",
    ])
    .env("UV_NO_PROGRESS", "1")
    .stdin(std::process::Stdio::null());
    let output = tokio::time::timeout(std::time::Duration::from_secs(120), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let bytes = std::fs::read(&out_path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// GET /api/v1/providers/models — the aggregate model dropdown feed:
/// every registered provider with its served model ids and readiness.
pub async fn aggregate_models(State(state): State<Arc<ControlPlaneState>>) -> ApiResult {
    let rows = ProviderRegistry::list(&state.db).map_err(crate::v4::err)?;
    let providers: Vec<Value> = rows
        .iter()
        .map(|row| {
            json!({
                "providerId": row.id,
                "name": row.name,
                "kind": row.kind,
                "dialect": row.dialect,
                "models": row.model_ids,
                "qualified": row.qualified_at.is_some(),
            })
        })
        .collect();
    ok(json!({"providers": providers}))
}

// ------------------------------------------------------- local API key

/// GET /api/v1/local-api-key — mint (once) and return the locally
/// scoped API key. Minting PERSISTS the key and turns the auth gate ON
/// (that is the point: the operator asks for a key when something
/// besides the local UI needs access).
pub async fn get_local_api_key(State(state): State<Arc<ControlPlaneState>>) -> ApiResult {
    let mut current = state
        .api_key
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if current.is_none() {
        current = Some(mint_and_store_key(&state));
    }
    ok(json!({
        "key": current,
        "header": crate::auth::API_KEY_HEADER,
        "usage": "send this value as the X-Browser-Use-API-Key header on /api/v4 calls",
    }))
}

/// POST /api/v1/local-api-key/rotate — mint a NEW key, persist it (the
/// old one stops working immediately).
pub async fn rotate_local_api_key(State(state): State<Arc<ControlPlaneState>>) -> ApiResult {
    let key = mint_and_store_key(&state);
    ok(json!({
        "key": key,
        "header": crate::auth::API_KEY_HEADER,
        "rotated": true,
    }))
}

fn mint_and_store_key(state: &ControlPlaneState) -> String {
    let key = crate::auth::generate_local_api_key();
    let _ = LocalConfig::set(&state.db, LOCAL_API_KEY_CONFIG, &key);
    *state
        .api_key
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(key.clone());
    key
}

// ------------------------------------------------------------ timeline

/// GET /api/v4/sessions/{session_id}/timeline — the Studio chat stream:
/// structured turns (prompt → workedSeconds → steps → final result →
/// judge) assembled from the durable run + event rows.
pub async fn session_timeline(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session_id): AxumPath<String>,
) -> ApiResult {
    let sid = crate::v4::parse_id(&session_id)?;
    // M11-02: lazy sync first — late worker writes surface even when
    // the post-turn hook raced the client.
    crate::v4b::sync_session_runs(&state, sid);
    let session = storage::SessionStore::get(&state.db, sid)
        .map_err(crate::v4::err)?
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(json!({"error": format!("session {session_id} not found")})),
            )
        })?;
    // Runs for this session (single project deployment — scan the list).
    let runs = storage::RunStore::list(&state.db, Some(&crate::v4::project_id()), 500)
        .map_err(crate::v4::err)?;
    let mut turns = Vec::new();
    for run in runs.iter().filter(|r| r.session_id == sid) {
        let events =
            storage::EventStore::list_for_run(&state.db, run.id).map_err(crate::v4::err)?;
        let mut steps: Vec<Value> = Vec::new();
        let mut worked_ms: u64 = 0;
        let mut turn_started: Option<chrono::DateTime<chrono::Utc>> = None;
        let mut final_result = run.final_result.clone();
        for ev in &events {
            let payload = &ev.payload_json;
            match ev.kind {
                core_domain::EventKind::RunOutputItem => match payload["type"].as_str() {
                    Some("turn_started") => turn_started = Some(ev.occurred_at),
                    Some("turn_finished") => {
                        if let Some(started) = turn_started {
                            worked_ms +=
                                u64::try_from((ev.occurred_at - started).num_milliseconds())
                                    .unwrap_or(0);
                        }
                        if let Some(r) = payload["final_result"].as_str() {
                            final_result = Some(r.to_string());
                        }
                    }
                    Some("tool_call") | Some("step") => {
                        let label = payload["label"].as_str().unwrap_or("step").to_string();
                        steps.push(json!({
                            "label": label,
                            "detail": payload["detail"].clone(),
                        }));
                    }
                    _ => {}
                },
                core_domain::EventKind::RunCompleted => {
                    final_result = payload["final_result"]
                        .as_str()
                        .map(String::from)
                        .or(final_result);
                }
                _ => {}
            }
        }
        turns.push(json!({
            "runId": run.id.to_string(),
            "prompt": run.task,
            "status": run.run_status.to_string(),
            "isSuccessful": run.is_successful,
            "workedSeconds": worked_ms / 1000,
            "steps": steps,
            "result": final_result,
            "judge": run.judgement,
        }));
    }
    // The live browser the session still owns (keep-alive), if any.
    let browser_session_id = state
        .browser_rt
        .live
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&sid)
        .map(|_| sid.to_string());
    ok(json!({
        "sessionId": session.id.to_string(),
        "title": session.title,
        "task": session.task,
        "status": session.status.to_string(),
        "browserSessionId": browser_session_id,
        "workspaceId": session.workspace_id.map(|w| w.to_string()),
        "turns": turns,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queries::ControlPlaneConfig;

    fn config_in(root: &std::path::Path) -> ControlPlaneConfig {
        ControlPlaneConfig {
            data_root: root.to_path_buf(),
            browsers_cache_root: root.join("browsers-cache"),
            chromium_path: Some(root.join("chromium-missing")),
            worker_dir: Some(root.join("host_worker")),
            uv: Some(root.join("uv-stub")),
            lm_studio_url: "http://127.0.0.1:9".to_string(),
            ollama_url: "http://127.0.0.1:9".to_string(),
            browser_session_timeout_secs: 3_600,
            share_ttl_secs: 86_400,
            captcha_solver_url: None,
            sandbox_mode: policy_security::SandboxMode::TrustedHost,
            egress_proxy_enabled: false,
        }
    }

    fn state_in(root: &std::path::Path) -> Arc<ControlPlaneState> {
        use std::sync::Arc as StdArc;
        let config = config_in(root);
        let db = storage::Db::open(&root.join("cp.sqlite")).expect("db");
        storage::migrations::apply(&db).expect("migrations");
        StdArc::new(ControlPlaneState {
            auth: crate::auth::AuthConfig::off(),
            api_key: Default::default(),
            db: StdArc::new(db),
            browser_rt: crate::v4b::BrowserRuntimeState::from_config(&config),
            config,
            meta: crate::ServerMeta::current(),
            secrets: Default::default(),
            step_runner: None,
            task_runner: None,
            slot_scheduler: Default::default(),
        })
    }

    #[tokio::test]
    async fn local_api_key_mints_persists_and_rotates() {
        let dir = tempfile::tempdir().expect("dir");
        let state = state_in(dir.path());
        assert_eq!(crate::auth::live_key(&state), None, "gate OFF at boot");
        let doc = get_local_api_key(State(Arc::clone(&state)))
            .await
            .expect("mint");
        let minted = doc["key"].as_str().expect("key").to_string();
        assert!(minted.starts_with("buse_") && minted.len() > 16);
        // The gate is ON now, and the persisted kv matches.
        assert_eq!(
            crate::auth::live_key(&state).as_deref(),
            Some(minted.as_str())
        );
        let persisted = storage::LocalConfig::get(&state.db, LOCAL_API_KEY_CONFIG).expect("kv");
        assert_eq!(persisted.as_deref(), Some(minted.as_str()));
        // Rotate: the old key stops working.
        let doc = rotate_local_api_key(State(Arc::clone(&state)))
            .await
            .expect("rotate");
        let rotated = doc["key"].as_str().expect("key").to_string();
        assert_ne!(rotated, minted);
        assert_eq!(
            crate::auth::live_key(&state).as_deref(),
            Some(rotated.as_str())
        );
    }

    #[tokio::test]
    async fn provider_upsert_qualifies_offline_honestly() {
        let dir = tempfile::tempdir().expect("dir");
        let state = state_in(dir.path());
        let doc = upsert_provider(
            State(Arc::clone(&state)),
            Json(json!({
                "id": "lm-studio",
                "name": "LM Studio",
                "kind": "lm_studio",
                "baseUrl": "http://127.0.0.1:9", // nothing listens — honest probe
                "dialect": "openai",
            })),
        )
        .await
        .expect("upsert");
        assert_eq!(doc["kind"], json!("lm_studio"));
        let doc = qualify_provider(State(Arc::clone(&state)), AxumPath("lm-studio".into()))
            .await
            .expect("qualify");
        assert_eq!(doc["qualification"]["reachable"], json!(false));
        assert!(doc["qualification"]["error"].as_str().is_some());
        assert_eq!(doc["models"], json!([]));
    }

    /// M13-03 (D19): `POST /api/v1/providers/{id}/qualify` runs the REAL
    /// capability suite (host_worker.qualification) when a worker env is
    /// reachable, persisting the capability matrix with the
    /// qualification; without uv it honestly falls back to the fast
    /// probe (`capabilitySuite: false`).
    #[tokio::test]
    async fn qualify_runs_the_capability_suite_when_worker_env_exists() {
        use axum::routing::{get as axum_get, post as axum_post};
        // Mock OpenAI-dialect server: models list + generic completions.
        let app = axum::Router::new()
            .route(
                "/v1/models",
                axum_get(|| async { axum::Json(json!({"data": [{"id": "mock-model"}]})) }),
            )
            .route(
                "/v1/chat/completions",
                axum_post(|| async {
                    axum::Json(json!({
                        "id": "chatcmpl-mock",
                        "object": "chat.completion",
                        "model": "mock-model",
                        "choices": [{
                            "index": 0,
                            "message": {"role": "assistant", "content": "pong"},
                            "finish_reason": "stop"
                        }],
                        "usage": {"prompt_tokens": 3, "completion_tokens": 2}
                    }))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = tempfile::tempdir().expect("dir");
        // Point the suite at the REAL worker checkout + let uv come from
        // PATH (the config_in stubs point at nonexistent paths).
        let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(std::path::Path::parent)
            .expect("repo root")
            .to_path_buf();
        let mut config = config_in(dir.path());
        config.worker_dir = Some(repo.join("python").join("host_worker"));
        config.uv = None;
        let db = storage::Db::open(&dir.path().join("cp.sqlite")).expect("db");
        storage::migrations::apply(&db).expect("migrations");
        let state: Arc<ControlPlaneState> = Arc::new(ControlPlaneState {
            auth: crate::auth::AuthConfig::off(),
            api_key: Default::default(),
            db: Arc::new(db),
            browser_rt: crate::v4b::BrowserRuntimeState::from_config(&config),
            config,
            meta: crate::ServerMeta::current(),
            secrets: Default::default(),
            step_runner: None,
            task_runner: None,
            slot_scheduler: Default::default(),
        });

        let provider = ProviderRegistry::upsert(
            &state.db,
            &storage::NewProvider {
                id: "mock-provider",
                name: "Mock Provider",
                kind: "custom",
                base_url: &format!("http://{addr}"),
                dialect: "openai",
                model_ids: &["mock-model".to_string()],
                vault_secret: None,
            },
        )
        .expect("upsert provider");
        assert_eq!(provider.id, "mock-provider");

        let doc = qualify_provider(State(Arc::clone(&state)), AxumPath("mock-provider".into()))
            .await
            .expect("qualify");
        let qual = &doc["qualification"];
        assert_eq!(qual["reachable"], json!(true), "fast probe: {qual}");
        if crate::runtime::locate_uv().is_some() {
            // The REAL proof: the capability matrix persisted.
            assert_eq!(qual["capabilitySuite"], json!(true), "suite ran: {qual}");
            let caps = qual["capabilities"].as_object().expect("capability record");
            assert!(caps.contains_key("chat"), "chat probe present: {caps:?}");
            assert!(caps.contains_key("tool_calling"), "tool probe present");
            assert!(
                caps.contains_key("vision_screenshot"),
                "vision probe present"
            );
        } else {
            // Honest fallback on hosts without uv (some CI runners).
            assert_eq!(qual["capabilitySuite"], json!(false));
            assert!(qual["capabilitySuiteReason"].as_str().is_some());
        }
    }

    #[tokio::test]
    async fn timeline_404s_unknown_sessions_and_shapes_real_ones() {
        let dir = tempfile::tempdir().expect("dir");
        let state = state_in(dir.path());
        let missing = session_timeline(
            State(Arc::clone(&state)),
            AxumPath("01a20000-0000-0000-0000-000000000000".into()),
        )
        .await;
        assert!(missing.is_err());
        // A real session (empty turns, workspace binding on first sync).
        let session = storage::SessionStore::create_with_context(
            &state.db,
            crate::v4::project_id(),
            Some("open the fixture page"),
            None,
            None,
        )
        .expect("session");
        let doc = session_timeline(State(Arc::clone(&state)), AxumPath(session.id.to_string()))
            .await
            .expect("timeline");
        assert_eq!(doc["turns"], json!([]));
        assert_eq!(doc["sessionId"], json!(session.id.to_string()));
    }
}
