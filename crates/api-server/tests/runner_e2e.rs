//! M7-01 (ADR-057) REAL e2e — gated behind `LBAP_M7_GATE=1` (downloads a
//! pinned Chromium for Testing tree on first run): the actual control
//! plane (`control_plane_router_in` + `POST /api/v4/runs`) drives a REAL
//! `python/host_worker` process + REAL Chromium to a completed run with
//! durable events/usage, then cancels a second run mid-flight.

use std::io::Read;
use std::path::PathBuf;

use axum::response::IntoResponse;
use axum::{Json, Router};
use serde_json::{json, Value};

fn python_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../python")
        .canonicalize()
        .expect("python checkout")
}

/// One-shot fixture LLM: the agent turn is answered with the browser-use
/// `done` tool call (success) so the run finishes on the first step.
async fn serve_fixture_llm() -> u16 {
    async fn handle_models() -> impl IntoResponse {
        Json(json!({"data": [{"id": "fixture-agent"}]}))
    }
    async fn handle_chat(Json(body): Json<Value>) -> impl IntoResponse {
        let has_done_tool = body
            .get("tools")
            .and_then(Value::as_array)
            .map(|tools| {
                tools.iter().any(|t| {
                    t.get("function")
                        .and_then(|f| f.get("name"))
                        .and_then(Value::as_str)
                        == Some("done")
                })
            })
            .unwrap_or(false);
        let message = if has_done_tool {
            json!({
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "call_done_1",
                    "type": "function",
                    "function": {"name": "done",
                                 "arguments": "{\"success\": true, \"data\": \"fixture task completed\"}"}
                }]
            })
        } else {
            json!({"role": "assistant", "content": "OK"})
        };
        Json(json!({
            "id": "chatcmpl-fixture",
            "object": "chat.completion",
            "created": 1_700_000_000u64,
            "model": body.get("model").cloned().unwrap_or(json!("fixture-agent")),
            "choices": [{"index": 0, "message": message, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 5, "completion_tokens": 4, "total_tokens": 9}
        }))
    }
    let app = Router::new()
        .route("/v1/models", axum::routing::get(handle_models))
        .route("/v1/chat/completions", axum::routing::post(handle_chat))
        .route("/chat/completions", axum::routing::post(handle_chat));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move { axum::serve(listener, app).await.expect("serve fixture") });
    port
}

fn proc_cmdline_contains(needle: &str) -> Vec<String> {
    let mut hits = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/proc") {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !name.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            if let Ok(mut cmdline) = std::fs::File::open(entry.path().join("cmdline")) {
                let mut buf = String::new();
                let _ = cmdline.read_to_string(&mut buf);
                if buf.replace('\0', " ").contains(needle) {
                    hits.push(format!("pid {name}"));
                }
            }
        }
    }
    hits
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m7_real_worker_run_completes_and_cancels() {
    if std::env::var("LBAP_M7_GATE").as_deref() != Ok("1") {
        eprintln!("SKIP: set LBAP_M7_GATE=1 to run the M7 real-worker e2e");
        return;
    }
    let llm_port = serve_fixture_llm().await;

    // Chromium: operator binary > system > pre-fetched zip (LBAP_M7_CFT_ZIP)
    // > pinned CfT install. Browsers root is PERSISTENT (env override —
    // re-extracting the ~550MB tree per run filled the disk once).
    let root = tempfile::tempdir().expect("temp root");
    let browsers_root = std::env::var("LBAP_M7_BROWSERS_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| root.path().join("browsers"));
    std::fs::create_dir_all(&browsers_root).expect("browsers root");
    let browsers_root_dl = browsers_root.clone();
    let executable = tokio::task::spawn_blocking(move || -> PathBuf {
        if let Ok(p) = std::env::var(browser_runtime::chromium::ENV_CHROMIUM_PATH) {
            return PathBuf::from(p);
        }
        if let Ok(p) = browser_runtime::chromium::detect_system_executable() {
            return p;
        }
        let fetch = |url: &str| -> Result<Vec<u8>, browser_runtime::chromium::BrowserError> {
            if let Ok(zip) = std::env::var("LBAP_M7_CFT_ZIP") {
                let path = PathBuf::from(&zip);
                if path.exists() {
                    return std::fs::read(&path).map_err(|e| {
                        browser_runtime::chromium::BrowserError::Io {
                            path: path.display().to_string(),
                            source: e,
                        }
                    });
                }
            }
            browser_runtime::chromium::http_fetch(url)
        };
        let installer = browser_runtime::chromium::ChromiumInstaller::new(&browsers_root_dl, fetch);
        installer.ensure_installed().expect("pinned CfT install")
    })
    .await
    .expect("join chromium");

    // Env BEFORE control_plane_router_in (from_env reads them). The
    // availability gate needs uv + worker dir + chromium + the fixture
    // LLM as the model endpoint.
    std::env::set_var("LBAP_CHROMIUM_PATH", &executable);
    std::env::set_var("LBAP_WORKER_DIR", python_dir().join("host_worker"));
    std::env::set_var("LBAP_LMSTUDIO_URL", format!("http://127.0.0.1:{llm_port}"));
    let data_root = root.path().join("data");
    let app = api_server::control_plane_router_in(data_root, false).expect("router");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });

    let client = reqwest::Client::new();

    // ---- Leg 1: a REAL run completes end-to-end.
    let created: Value = client
        .post(format!("{base}/api/v4/runs"))
        .json(&json!({"task": "Open the fixture page and finish", "model": "fixture-agent"}))
        .send()
        .await
        .expect("create run")
        .json()
        .await
        .expect("create json");
    assert_eq!(created["status"], "queued", "201 contract: {created}");
    let run_id = created["id"].as_str().expect("run id").to_string();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let mut final_summary: Value = Value::Null;
    while std::time::Instant::now() < deadline {
        let summary: Value = client
            .get(format!("{base}/api/v4/runs/{run_id}"))
            .send()
            .await
            .expect("get run")
            .json()
            .await
            .expect("run json");
        let status = summary["status"].as_str().unwrap_or("");
        if matches!(status, "completed" | "failed" | "cancelled") {
            final_summary = summary;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    assert_eq!(
        final_summary["status"],
        "completed",
        "REAL worker run must complete: {}",
        serde_json::to_string_pretty(&final_summary).unwrap_or_default()
    );
    assert!(
        final_summary["result"].is_string(),
        "final result persisted: {final_summary}"
    );

    // Events + usage are DURABLE (the IPC stream wrote them).
    let events: Value = client
        .get(format!("{base}/api/v4/runs/{run_id}/events"))
        .send()
        .await
        .expect("events")
        .json()
        .await
        .expect("events json");
    let items = events["events"].as_array().cloned().unwrap_or_default();
    assert!(items.len() >= 3, "real event stream: {}", events);
    let types: Vec<String> = items
        .iter()
        .filter_map(|e| e["type"].as_str().map(String::from))
        .collect();
    assert!(
        types
            .iter()
            .any(|t| t.contains("created") || t.contains("run")),
        "run lifecycle events present: {types:?}"
    );

    // ---- Leg 2: cancel kills the worker process group.
    let created2: Value = client
        .post(format!("{base}/api/v4/runs"))
        .json(&json!({"task": "cancel me quickly", "model": "fixture-agent"}))
        .send()
        .await
        .expect("create run 2")
        .json()
        .await
        .expect("create json 2");
    let run2 = created2["id"].as_str().expect("run2 id").to_string();
    // Deterministic cancel: wait until the worker child is REGISTERED
    // (the run left `queued`), THEN cancel — a pre-spawn cancel would
    // leave the late-spawned worker running to completion.
    let mut was_running = false;
    for _ in 0..60 {
        let s: Value = client
            .get(format!("{base}/api/v4/runs/{run2}/status"))
            .send()
            .await
            .expect("status2")
            .json()
            .await
            .expect("status2 json");
        if s["status"].as_str() == Some("running") {
            was_running = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    assert!(was_running, "run2 must reach running before cancel");
    let cancelled: Value = client
        .post(format!("{base}/api/v4/runs/{run2}/cancel"))
        .send()
        .await
        .expect("cancel")
        .json()
        .await
        .expect("cancel json");
    assert_eq!(cancelled["status"], "cancelled", "{cancelled}");
    // Grace: the worker group dies after the cancel; uv+worker processes
    // for THIS run must be gone (orphan check by run-unique marker).
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    let marker = "host_worker.worker";
    let alive = proc_cmdline_contains(marker);
    eprintln!("[m7] remaining worker processes after cancel: {alive:?}");
    // The FIRST run's worker exited politely; cancel killed the second.
    // Nothing may outlive the test.
    assert!(
        alive.is_empty(),
        "orphaned worker processes after cancel: {alive:?}"
    );
}
