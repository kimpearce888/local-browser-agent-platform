//! M7-01 (ADR-057) REAL e2e — gated behind `LBAP_M7_GATE=1` (downloads a
//! pinned Chromium for Testing tree on first run): the actual control
//! plane (`control_plane_router_in` + `POST /api/v4/runs`) drives a REAL
//! `python/host_worker` process + REAL Chromium to a completed run with
//! durable events/usage, then cancels a second run mid-flight.

use std::io::Read;
use std::path::PathBuf;

use axum::extract::State as AxumState;
use axum::response::IntoResponse;
use axum::{Json, Router};
use serde_json::{json, Value};

fn python_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../python")
        .canonicalize()
        .expect("python checkout")
}

/// Per-test-process agent-turn counter: cells 0/2 navigate (runs 1/2),
/// cells 1/3 deliver via the real `finish` tool.
static AGENT_TURN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

async fn serve_fixture_llm(port_cell: std::sync::Arc<std::sync::atomic::AtomicU16>) -> u16 {
    async fn handle_models() -> impl IntoResponse {
        Json(json!({"data": [{"id": "fixture-agent"}]}))
    }
    async fn fixture_page() -> impl IntoResponse {
        (
            [(axum::http::header::CONTENT_TYPE, "text/html".to_string())],
            "<html><head><title>LBAP HAR Fixture</title></head><body><h1>fixture</h1></body></html>",
        )
    }
    async fn handle_chat(
        AxumState(port_cell): AxumState<std::sync::Arc<std::sync::atomic::AtomicU16>>,
        Json(body): Json<Value>,
    ) -> impl IntoResponse {
        // browser-use 1.0.9's DELIVERY tool is `finish` (agent/loop.py:
        // DELIVERY_TOOLS = ['finish_from_repl', 'finish']) — the agent
        // turn is identified by THAT tool being offered.
        let is_agent_turn = body
            .get("tools")
            .and_then(Value::as_array)
            .map(|tools| {
                tools.iter().any(|t| {
                    t.get("function")
                        .and_then(|f| f.get("name"))
                        .and_then(Value::as_str)
                        == Some("finish")
                })
            })
            .unwrap_or(false);
        let message = if is_agent_turn {
            let turn = AGENT_TURN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            // Cells 0-2 (run 1) / 4-6 (run 2) NAVIGATE — the REPL cell
            // races the daemon on a cold page, so retries are built in.
            // Later cells deliver via the real `finish` tool.
            let nav_cells: &[usize] = if turn < 3 { &[0, 1, 2] } else { &[4, 5, 6] };
            if nav_cells.contains(&turn) {
                let url = format!(
                    "http://127.0.0.1:{}/fixture",
                    port_cell.load(std::sync::atomic::Ordering::SeqCst)
                );
                let code = format!("cdp('Page.navigate', url='{url}')");
                json!({
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_nav",
                        "type": "function",
                        "function": {"name": "python",
                                     "arguments": json!({"code": code}).to_string()}
                    }]
                })
            } else {
                json!({
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_finish_1",
                        "type": "function",
                        "function": {"name": "finish",
                                     "arguments": "{\"result\": \"fixture task completed\", \"success\": true}"}
                    }]
                })
            }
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
        .route(
            "/v1/chat/completions",
            axum::routing::post(handle_chat).with_state(std::sync::Arc::clone(&port_cell)),
        )
        .route(
            "/chat/completions",
            axum::routing::post(handle_chat).with_state(std::sync::Arc::clone(&port_cell)),
        )
        .route("/fixture", axum::routing::get(fixture_page));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    port_cell.store(port, std::sync::atomic::Ordering::SeqCst);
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
    let port_cell = std::sync::Arc::new(std::sync::atomic::AtomicU16::new(0));
    let llm_port = serve_fixture_llm(std::sync::Arc::clone(&port_cell)).await;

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
    // M7-02b (ADR-058): the HAR capture gate resolves at router build —
    // this leg proves the whole ownership chain (launch -> pump ->
    // traffic -> stop -> artifact store).
    std::env::set_var("LBAP_HAR_CAPTURE", "1");
    // M7-03 (ADR-059): recording rides the same gate discipline — the
    // stop leg then proves a REAL playable MP4 (ffprobe below).
    std::env::set_var("LBAP_RECORDING", "1");
    let data_root = root.path().join("data");
    let app = api_server::control_plane_router_in(data_root.clone(), false).expect("router");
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
    if final_summary.is_null() {
        let evs: Value = client
            .get(format!("{base}/api/v4/runs/{run_id}/events"))
            .send()
            .await
            .expect("events on failure")
            .json()
            .await
            .expect("events json on failure");
        eprintln!(
            "[m7][diag] events: {}",
            serde_json::to_string_pretty(&evs).unwrap_or_default()
        );
        let log_path = data_root
            .join("worker-runs")
            .join(&run_id)
            .join("worker.log");
        if let Ok(log) = std::fs::read_to_string(&log_path) {
            eprintln!(
                "[m7][diag] worker.log tail: {}",
                log.chars()
                    .rev()
                    .take(3000)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect::<String>()
            );
        }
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

    // ---- Leg 1.5 (M7-02b): stop the session -> HAR finalized into the
    // artifact store. The agent navigated to the fixture page FIRST, so
    // the collector collapsed real Network events into entries.
    let session_id = created["sessionId"]
        .as_str()
        .expect("sessionId")
        .to_string();
    // Deterministic real traffic: open a NEW TAB on the live DevTools
    // endpoint pointed at the fixture page — a real page load whose
    // Network.* events the session collector collapses into entries.
    let view: Value = client
        .get(format!("{base}/api/v4/browsers/{session_id}"))
        .send()
        .await
        .expect("session view")
        .json()
        .await
        .expect("session view json");
    let cdp_url = view["cdpUrl"].as_str().expect("live cdpUrl").to_string();
    let cdp_port: u16 = cdp_url
        .rsplit("127.0.0.1:")
        .next()
        .and_then(|rest| rest.split('/').next())
        .and_then(|p| p.parse().ok())
        .expect("cdp port from url");
    let new_tab = format!(
        "http://127.0.0.1:{cdp_port}/json/new?http://127.0.0.1:{}/fixture",
        port_cell.load(std::sync::atomic::Ordering::SeqCst)
    );
    let tab = client.put(&new_tab).send().await.expect("cdp /json/new");
    eprintln!(
        "[m7] devtools new-tab: {} {}",
        tab.status(),
        tab.text()
            .await
            .unwrap_or_default()
            .chars()
            .take(120)
            .collect::<String>()
    );
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    let stopped: Value = client
        .patch(format!("{base}/api/v4/browsers/{session_id}"))
        .json(&json!({"action": "stop"}))
        .send()
        .await
        .expect("stop session")
        .json()
        .await
        .expect("stop json");
    eprintln!(
        "[m7] stop reply status: {}",
        stopped
            .get("status")
            .map(Value::to_string)
            .unwrap_or_default()
    );
    // ArtifactStore layout: <root>/artifacts/<component>/<name>.
    let mut har_path: Option<PathBuf> = None;
    let storage_dir = data_root.join("storage").join("artifacts");
    let dir_opt = std::fs::read_dir(&storage_dir).ok();
    if dir_opt.is_none() {
        // Diagnose: session metadata + the worker's own log.
        let view: Value = client
            .get(format!("{base}/api/v4/browsers/{session_id}"))
            .send()
            .await
            .expect("view on diag")
            .json()
            .await
            .expect("view json on diag");
        eprintln!(
            "[m7][diag] session: {}",
            serde_json::to_string_pretty(&view).unwrap_or_default()
        );
        let log_path = data_root
            .join("worker-runs")
            .join(&run_id)
            .join("worker.log");
        if let Ok(log) = std::fs::read_to_string(&log_path) {
            let tail: String = log.chars().rev().take(2500).collect();
            eprintln!(
                "[m7][diag] worker.log tail: {}",
                tail.chars().rev().collect::<String>()
            );
        } else {
            eprintln!("[m7][diag] worker.log missing at {}", log_path.display());
        }
    }
    for entry in dir_opt.expect("storage dir") {
        let p = entry.expect("entry").path();
        if p.file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.starts_with("session-"))
            .unwrap_or(false)
            && p.join("network.har").is_file()
        {
            har_path = Some(p.join("network.har"));
        }
    }
    let har_path = har_path.unwrap_or_else(|| {
        // Recursive fallback: the artifact store's exact layout is an
        // implementation detail — find the file, then pin the layout.
        fn walk(dir: &PathBuf, out: &mut Vec<PathBuf>) {
            if let Ok(entries) = std::fs::read_dir(dir) {
                for e in entries.flatten() {
                    let p = e.path();
                    if p.is_dir() {
                        walk(&p, out);
                    } else if p.file_name().and_then(|n| n.to_str()) == Some("network.har") {
                        out.push(p);
                    }
                }
            }
        }
        let mut found = Vec::new();
        walk(&data_root, &mut found);
        let _ = &stopped;
        found
            .first()
            .cloned()
            .unwrap_or_else(|| panic!("redacted HAR 1.2 registered in the artifact store on stop"))
    });
    let har: Value = serde_json::from_slice(&std::fs::read(&har_path).expect("har bytes"))
        .expect("har 1.2 json");
    assert_eq!(har["log"]["version"], "1.2");
    let har_entries = har["log"]["entries"].as_array().expect("entries");
    assert!(
        !har_entries.is_empty(),
        "real navigation traffic was captured"
    );
    eprintln!(
        "[m7] HAR registered: {} entries at {}",
        har_entries.len(),
        har_path.display()
    );

    // ---- Leg 1.6 (M7-03): the stop finalized the wall-clock-paced
    // MP4 recorder — real screencast frames (the worker's navigation)
    // -> playable file, ffprobe-verified codec + duration.
    let view: Value = client
        .get(format!("{base}/api/v4/browsers/{session_id}"))
        .send()
        .await
        .expect("view for recording")
        .json()
        .await
        .expect("view json for recording");
    assert_eq!(
        view["recordingAvailable"], true,
        "recording available on the session view: {}",
        view["recordingUrl"]
    );
    assert!(
        view["recordingUrl"].is_string(),
        "recordingUrl populated: {}",
        view["recordingUrl"]
    );
    let rec_component = view["recordingUrl"].as_str().expect("recordingUrl");
    let rec_path = data_root
        .join("storage")
        .join("artifacts")
        .join(format!("{rec_component}.mp4"));
    let rec_path = if rec_path.is_file() {
        rec_path
    } else {
        // the store keeps the source extension the recorder chose
        let mut found = None;
        let base = data_root.join("storage").join("artifacts");
        if let Ok(mut entries) = std::fs::read_dir(&base) {
            while let Some(Ok(e)) = entries.next() {
                let candidate = e.path().join("recording.mp4");
                if candidate.is_file() {
                    found = Some(candidate);
                }
            }
        }
        found.expect("recording artifact in the store")
    };
    let probe = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(&rec_path)
        .output()
        .expect("ffprobe recording");
    let pj: Value = serde_json::from_slice(&probe.stdout).expect("ffprobe json");
    let rec_duration: f64 = pj["format"]["duration"]
        .as_str()
        .and_then(|d| d.parse().ok())
        .unwrap_or(0.0);
    assert!(
        rec_duration >= 1.0,
        "real recording duration {rec_duration}"
    );
    let rec_codec = pj["streams"][0]["codec_name"].as_str().unwrap_or("");
    assert!(
        rec_codec == "h264" || rec_codec == "vp8",
        "codec honest: {rec_codec}"
    );
    eprintln!(
        "[m7] recording: {rec_codec} {}s at {}",
        rec_duration,
        rec_path.display()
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

    // ---- Leg 3 (M7-04, ADR-060): proxy providers + authenticated
    // chain. A REAL hand-rolled HTTP CONNECT upstream, a registered
    // provider, a health probe, a launch-time custom assignment, real
    // browser traffic THROUGH the chain (the DevTools tab load), and a
    // live rotation on the same endpoint.
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    async fn spawn_connect_upstream() -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("upstream bind");
        let port = listener.local_addr().expect("upstream addr").port();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    loop {
                        if sock.read(&mut byte).await.unwrap_or(0) == 0 {
                            return;
                        }
                        head.push(byte[0]);
                        if head.ends_with(b"\r\n\r\n") {
                            break;
                        }
                    }
                    let head_str = String::from_utf8_lossy(&head).to_string();
                    let target = head_str
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("")
                        .to_string();
                    let _ = sock
                        .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                        .await;
                    let (host, port) = target
                        .rsplit_once(':')
                        .and_then(|(h, p)| p.parse::<u16>().ok().map(|p| (h.to_string(), p)))
                        .expect("upstream target");
                    let Ok(mut target_stream) =
                        tokio::net::TcpStream::connect((host.as_str(), port)).await
                    else {
                        return;
                    };
                    let _ = tokio::io::copy_bidirectional(&mut sock, &mut target_stream).await;
                });
            }
        });
        port
    }
    let upstream_port = spawn_connect_upstream().await;

    let provider: Value = client
        .post(format!("{base}/api/v4/proxies/providers"))
        .json(&json!({
            "name": "e2e-upstream",
            "kind": "http",
            "url": format!("127.0.0.1:{upstream_port}"),
            "costPerGbCents": 500
        }))
        .send()
        .await
        .expect("create provider")
        .json()
        .await
        .expect("create provider json");
    assert_eq!(provider["kind"], "http");
    assert_eq!(provider["status"], "unknown");
    let provider_id = provider["id"].as_str().expect("provider id").to_string();

    let providers: Value = client
        .get(format!("{base}/api/v4/proxies/providers"))
        .send()
        .await
        .expect("list providers")
        .json()
        .await
        .expect("list providers json");
    assert!(
        providers["items"]
            .as_array()
            .expect("items")
            .iter()
            .any(|p| p["id"].as_str() == Some(provider_id.as_str())),
        "provider listed"
    );

    let health: Value = client
        .post(format!("{base}/api/v4/proxies/providers/{provider_id}/health"))
        .json(&json!({"targetUrl": format!("http://127.0.0.1:{}/fixture", port_cell.load(std::sync::atomic::Ordering::SeqCst))}))
        .send()
        .await
        .expect("health")
        .json()
        .await
        .expect("health json");
    assert_eq!(
        health["status"], "healthy",
        "health through the real chain: {health}"
    );
    let latency = health["latencyMs"].as_i64().expect("latency");
    assert!(latency >= 0);
    eprintln!("[m7] provider healthy in {latency} ms");

    // Launch-time custom assignment: the chain is born BEFORE the
    // browser (Chromium gets --proxy-server from the start).
    let created3: Value = client
        .post(format!("{base}/api/v4/browsers"))
        .json(&json!({
            "task": "proxied session",
            "proxy": {"mode": "custom", "url": format!("http://127.0.0.1:{upstream_port}")}
        }))
        .send()
        .await
        .expect("proxied session")
        .json()
        .await
        .expect("proxied session json");
    // POST /api/v4/browsers returns the browser view — the id field is
    // "id" (runs return "sessionId"; sessions are the durable truth).
    let proxied_id = created3["id"]
        .as_str()
        .unwrap_or_else(|| {
            panic!(
                "proxied session launch failed: {}",
                serde_json::to_string_pretty(&created3).unwrap_or_default()
            )
        })
        .to_string();

    let proxy_view: Value = client
        .get(format!("{base}/api/v4/browsers/{proxied_id}/proxy"))
        .send()
        .await
        .expect("proxy view")
        .json()
        .await
        .expect("proxy view json");
    assert_eq!(proxy_view["mode"], "custom");
    let chain_port = proxy_view["localProxy"]["port"]
        .as_u64()
        .expect("chain port");

    // REAL traffic through the chain: the browser's page load.
    let cdp_view3: Value = client
        .get(format!("{base}/api/v4/browsers/{proxied_id}"))
        .send()
        .await
        .expect("proxied view")
        .json()
        .await
        .expect("proxied view json");
    let cdp_url3 = cdp_view3["cdpUrl"]
        .as_str()
        .expect("proxied cdpUrl")
        .to_string();
    let cdp_port3: u16 = cdp_url3
        .rsplit("127.0.0.1:")
        .next()
        .and_then(|rest| rest.split('/').next())
        .and_then(|p| p.parse().ok())
        .expect("proxied cdp port");
    let tab3 = client
        .put(format!(
            "http://127.0.0.1:{cdp_port3}/json/new?http://127.0.0.1:{}/fixture",
            port_cell.load(std::sync::atomic::Ordering::SeqCst)
        ))
        .send()
        .await
        .expect("proxied tab");
    assert!(
        tab3.status().is_success(),
        "proxied tab load: {}",
        tab3.status()
    );
    tokio::time::sleep(std::time::Duration::from_millis(1800)).await;

    let proxy_view: Value = client
        .get(format!("{base}/api/v4/browsers/{proxied_id}/proxy"))
        .send()
        .await
        .expect("proxy view 2")
        .json()
        .await
        .expect("proxy view 2 json");
    let chain_bytes = proxy_view["bytes"].as_u64().unwrap_or(0);
    assert!(
        chain_bytes > 0,
        "REAL traffic counted through the chain: {proxy_view}"
    );
    assert!(
        proxy_view["proxyUsedMb"]
            .as_str()
            .map(|s| s != "0.00")
            .unwrap_or(false),
        "proxyUsedMb honest: {}",
        proxy_view["proxyUsedMb"]
    );
    eprintln!("[m7] chain bytes: {chain_bytes} through the launch-time endpoint");

    // LIVE rotation: same endpoint, new upstream — the browser never
    // relaunches.
    let rotation: Value = client
        .patch(format!("{base}/api/v4/browsers/{proxied_id}/proxy"))
        .json(&json!({
            "mode": "managed",
            "providerId": provider_id
        }))
        .send()
        .await
        .expect("rotation")
        .json()
        .await
        .expect("rotation json");
    assert_eq!(rotation["mode"], "managed");
    assert_eq!(
        rotation["localProxy"]["port"].as_u64(),
        Some(chain_port),
        "one endpoint for the session's whole life"
    );
    assert_eq!(rotation["effectiveAtLaunch"], true, "rotation is live");

    // direct mode tears the chain down.
    let teardown: Value = client
        .patch(format!("{base}/api/v4/browsers/{proxied_id}/proxy"))
        .json(&json!({"mode": "direct"}))
        .send()
        .await
        .expect("teardown")
        .json()
        .await
        .expect("teardown json");
    assert_eq!(teardown["mode"], "direct");
    assert!(teardown["localProxy"].is_null());
    eprintln!("[m7] proxy provider leg complete");

    // ---- Leg 4 (M7-05): MV3 extension loading + real launch flags.
    // A REAL minimal MV3 zip is uploaded, registered, then a browser
    // session is created with it enabled + allowResizing=false +
    // pdfRendererEnabled=false — the chrome process cmdline must carry
    // --load-extension (unpacked, sha-verified), --window-size and
    // --disable-features=PdfOopif.
    use sha2::{Digest, Sha256};
    let manifest_json = br#"{"manifest_version": 3, "name": "e2e-ext", "version": "1.0.0"}"#;
    let mut zip_buf = Vec::new();
    {
        let writer = std::io::Cursor::new(&mut zip_buf);
        let mut zip = zip::ZipWriter::new(writer);
        let opts: zip::write::SimpleFileOptions = Default::default();
        zip.start_file("manifest.json", opts)
            .expect("manifest entry");
        std::io::Write::write_all(&mut zip, manifest_json).expect("manifest bytes");
        zip.start_file("background.js", opts).expect("bg entry");
        std::io::Write::write_all(&mut zip, b"// service worker").expect("bg bytes");
        zip.finish().expect("zip finish");
    }
    let digest = Sha256::digest(&zip_buf);
    let _sha_hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let part = reqwest::multipart::Part::bytes(zip_buf.clone())
        .file_name("e2e-ext.zip")
        .mime_str("application/zip")
        .expect("mime");
    let form = reqwest::multipart::Form::new()
        .text("name", "e2e-ext")
        .text("version", "1.0.0")
        .part("zip", part);
    let uploaded: Value = client
        .post(format!("{base}/api/v4/extensions"))
        .multipart(form)
        .send()
        .await
        .expect("upload extension")
        .json()
        .await
        .expect("upload extension json");
    let ext_id = uploaded["id"].as_str().expect("extension id").to_string();
    assert_eq!(
        uploaded["enabled"], false,
        "extensions start disabled until reviewed"
    );
    // Enable it (permission review accepted) via the update surface.
    let enabled: Value = client
        .patch(format!("{base}/api/v4/extensions/{ext_id}"))
        .json(&json!({"enabled": true}))
        .send()
        .await
        .expect("enable extension")
        .json()
        .await
        .expect("enable extension json");
    assert_eq!(enabled["enabled"], true);
    eprintln!("[m7] extension uploaded + enabled: {ext_id}");

    // Launch can flake on a loaded sandbox (DevToolsActivePort timeout)
    // — retry once with a fresh session before giving up.
    let mut created4: Value = json!(null);
    let mut ext_session_id = String::new();
    for attempt in 0..2u8 {
        created4 = client
            .post(format!("{base}/api/v4/browsers"))
            .json(&json!({
                "task": "extension session",
                "extensionIds": [ext_id],
                "allowResizing": false,
                "pdfRendererEnabled": false,
                "browserScreenWidth": 1024,
                "browserScreenHeight": 768
            }))
            .send()
            .await
            .expect("extension session")
            .json()
            .await
            .expect("extension session json");
        if let Some(id) = created4["id"].as_str() {
            ext_session_id = id.to_string();
            break;
        }
        eprintln!(
            "[m7] extension session launch attempt {} failed, retrying",
            attempt + 1
        );
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
    assert!(
        !ext_session_id.is_empty(),
        "extension session launch failed twice: {}",
        serde_json::to_string_pretty(&created4).unwrap_or_default()
    );

    // The chrome process really runs with the flags.
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    // proc_cmdline_contains returns "pid N" labels — verify the REAL
    // cmdline of the hit.
    // proc_cmdline_contains returns "pid N" labels — the scan can hit
    // THIS test's own shell (the script text contains the needle), so
    // only CHROME processes count.
    let load_hits: Vec<String> = proc_cmdline_contains("--load-extension=")
        .into_iter()
        .filter(|hit| {
            std::fs::read_to_string(format!(
                "/proc/{}/comm",
                hit.strip_prefix("pid ").unwrap_or("0")
            ))
            .map(|c| c.trim().contains("chrome"))
            .unwrap_or(false)
        })
        .collect();
    assert!(
        !load_hits.is_empty(),
        "chrome carries --load-extension (none found)"
    );
    let pid = load_hits[0]
        .strip_prefix("pid ")
        .expect("pid label")
        .to_string();
    let cmdline = std::fs::read_to_string(format!("/proc/{pid}/cmdline"))
        .unwrap_or_default()
        .replace('\0', " ");
    assert!(
        cmdline.contains(&format!("extensions/{ext_id}")),
        "--load-extension points at the unpacked dir: {cmdline}"
    );
    assert!(
        cmdline.contains("--window-size=1024,768"),
        "allowResizing=false locks the window: {cmdline}"
    );
    assert!(
        cmdline.contains("--disable-features=PdfOopif"),
        "pdfRendererEnabled=false is real: {cmdline}"
    );
    // The unpacked dir has the verified manifest.
    let manifest_path = data_root
        .join("extensions")
        .join(&ext_id)
        .join("manifest.json");
    assert!(
        manifest_path.is_file(),
        "extension unpacked to {}",
        manifest_path.display()
    );
    eprintln!("[m7] extension loaded + flags verified");

    let _ = client
        .patch(format!("{base}/api/v4/browsers/{ext_session_id}"))
        .json(&json!({"action": "stop"}))
        .send()
        .await;

    // ---- Leg 5 (M7-06, ADR-061): REAL OAuth2+PKCE against a local mock
    // IdP + signed outbound webhooks with a signature-verifying
    // receiver, the retry ledger, and the chat bridge.
    // A hand-rolled HTTP server that plays BOTH roles (mock IdP when the
    // path starts /oauth/, webhook receiver otherwise). 500s only for
    // the /fail path (the retry/DLQ fixture).
    let idp = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("idp bind");
    let idp_port = idp.local_addr().expect("idp addr").port();
    /// (path, signature, body, X-LBAP-Timestamp) per received request.
    type ReceiverHit = (String, String, String, String);
    let receiver_log: std::sync::Arc<std::sync::Mutex<Vec<ReceiverHit>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    {
        let log = std::sync::Arc::clone(&receiver_log);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = idp.accept().await else {
                    break;
                };
                let log = std::sync::Arc::clone(&log);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let first = req.lines().next().unwrap_or("").to_string();
                    let path = first.split(' ').nth(1).unwrap_or("").to_string();
                    let body_start = req.find("\r\n\r\n").map(|i| i + 4).unwrap_or(req.len());
                    let body = req[body_start..].to_string();
                    let header = |name: &str| {
                        req.lines()
                            .find(|l| l.to_ascii_lowercase().starts_with(&format!("{name}:")))
                            .map(|l| l.split_once(':').unwrap().1.trim().to_string())
                            .unwrap_or_default()
                    };
                    let sig = header("x-lbap-signature");
                    let lbap_ts = header("x-lbap-timestamp");
                    log.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push((path.clone(), sig.clone(), body.clone(), lbap_ts.clone()));
                    let reply = if path.starts_with("/oauth/authorize") {
                        // Mock IdP: issue a single-use code for the state.
                        let state = path
                            .split("state=")
                            .nth(1)
                            .map(|s| s.split('&').next().unwrap_or("").to_string())
                            .unwrap_or_default();
                        let payload = format!(r#"{{"code": "mock-code-for-{state}"}}"#);
                        format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", payload.len(), payload)
                    } else if path.starts_with("/oauth/token") {
                        // Mock token endpoint: echo the code, rotate the refresh.
                        let has_verifier = body.contains("code_verifier=");
                        let payload = format!(
                            r#"{{"access_token": "at-{}", "refresh_token": "rt-{}", "token_type": "bearer", "expires_in": 3600}}"#,
                            if has_verifier {
                                "pkce-ok"
                            } else {
                                "missing-verifier"
                            },
                            if has_verifier { "rotated" } else { "none" },
                        );
                        format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", payload.len(), payload)
                    } else if path.starts_with("/oauth/revoke") {
                        "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_string()
                    } else if path.starts_with("/fail") {
                        "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    } else {
                        "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_string()
                    };
                    let _ = sock.write_all(reply.as_bytes()).await;
                });
            }
        });
    }
    let idp_base = format!("http://127.0.0.1:{idp_port}");
    // SAFETY: e2e-scoped OAuth configuration (per-provider env).
    std::env::set_var("LBAP_OAUTH_AGENTMAIL_CLIENT_ID", "lbap-e2e-client");
    std::env::set_var(
        "LBAP_OAUTH_AGENTMAIL_AUTH_URL",
        format!("{idp_base}/oauth/authorize"),
    );
    std::env::set_var(
        "LBAP_OAUTH_AGENTMAIL_TOKEN_URL",
        format!("{idp_base}/oauth/token"),
    );
    std::env::set_var(
        "LBAP_OAUTH_AGENTMAIL_REVOKE_URL",
        format!("{idp_base}/oauth/revoke"),
    );
    std::env::set_var("LBAP_OAUTH_AGENTMAIL_SCOPES", "mail.read mail.send");
    std::env::set_var("LBAP_VAULT_PASSPHRASE", "e2e-vault-passphrase");

    // authorize: a REAL OAuth2+PKCE URL with a single-use state.
    let auth: Value = client
        .post(format!("{base}/api/v4/integrations/agentmail/authorize"))
        .json(&json!({"redirectUri": "http://127.0.0.1:8787/oauth/callback"}))
        .send()
        .await
        .expect("authorize")
        .json()
        .await
        .expect("authorize json");
    let auth_url = auth["authorizationUrl"]
        .as_str()
        .expect("authUrl")
        .to_string();
    let state = auth["state"].as_str().expect("state").to_string();
    assert!(
        auth_url.contains("code_challenge_method=S256"),
        "PKCE S256 in the URL: {auth_url}"
    );
    assert!(auth_url.contains("client_id=lbap-e2e-client"));

    // The user's browser hits the IdP; the IdP issues a code.
    let code_req = client
        .get(format!("{idp_base}/oauth/authorize?state={state}"))
        .send()
        .await
        .expect("idp authorize")
        .json::<Value>()
        .await
        .expect("idp authorize json");
    let code = code_req["code"].as_str().expect("idp code").to_string();

    // The callback: state verified, code exchanged with the verifier,
    // tokens sealed into the vault, connection marked connected.
    let cb: Value = client
        .get(format!(
            "{base}/api/v4/integrations/agentmail/callback?code={code}&state={state}"
        ))
        .send()
        .await
        .expect("callback")
        .json()
        .await
        .expect("callback json");
    assert_eq!(cb["isConnected"], true, "callback connects: {cb}");
    let expires_at = cb["tokenExpiresAt"].as_str().expect("expires").to_string();

    // status: connected, refresh token present, tokens NOT on the wire.
    let status: Value = client
        .get(format!("{base}/api/v4/integrations/agentmail/status"))
        .send()
        .await
        .expect("status")
        .json()
        .await
        .expect("status json");
    assert_eq!(status["isConnected"], true);
    assert_eq!(status["hasRefreshToken"], true);
    assert!(
        status.get("accessToken").is_none(),
        "tokens never leave the vault"
    );

    // refresh: the sealed refresh token rotates the access token.
    let refreshed: Value = client
        .post(format!("{base}/api/v4/integrations/agentmail/refresh"))
        .send()
        .await
        .expect("refresh")
        .json()
        .await
        .expect("refresh json");
    assert_eq!(refreshed["isConnected"], true, "refresh ok: {refreshed}");
    assert_eq!(refreshed["rotated"], true);
    let expires_at2 = refreshed["tokenExpiresAt"]
        .as_str()
        .expect("expires2")
        .to_string();
    assert!(expires_at2 > expires_at, "expiry moved forward");

    // CSRF honesty: a wrong state burns the row's pending state.
    let bad_cb_status = client
        .get(format!(
            "{base}/api/v4/integrations/agentmail/callback?code=x&state=wrong-state"
        ))
        .send()
        .await
        .expect("bad callback")
        .status();
    assert_eq!(
        bad_cb_status,
        axum::http::StatusCode::BAD_REQUEST,
        "wrong state refused"
    );

    // disconnect + revoke: vault wiped, row disconnected.
    let disc: Value = client
        .post(format!("{base}/api/v4/integrations/agentmail/disconnect"))
        .json(&json!({"revoke": true}))
        .send()
        .await
        .expect("disconnect")
        .json()
        .await
        .expect("disconnect json");
    assert_eq!(disc["isConnected"], false);
    assert_eq!(disc["revokedUpstream"], true);
    let status: Value = client
        .get(format!("{base}/api/v4/integrations/agentmail/status"))
        .send()
        .await
        .expect("status after disconnect")
        .json()
        .await
        .expect("status json");
    assert_eq!(status["hasRefreshToken"], false, "vault record wiped");
    eprintln!("[m7] OAuth2+PKCE leg complete");

    // ---- Signed webhooks: create, test-deliver (signature verified at
    // the receiver), fail-with-backoff, and the chat bridge.
    let webhook_secret = "e2e-hmac-secret";
    let hook_ok: Value = client
        .post(format!("{base}/api/v4/webhooks"))
        .json(&json!({
            "url": format!("{idp_base}/hook-ok"),
            "secret": webhook_secret,
            "events": ["webhook.test", "run.completed"],
            "format": "json"
        }))
        .send()
        .await
        .expect("create webhook")
        .json()
        .await
        .expect("create webhook json");
    let hook_ok_id = hook_ok["id"].as_str().expect("hook id").to_string();
    let hook_fail: Value = client
        .post(format!("{base}/api/v4/webhooks"))
        .json(&json!({
            "url": format!("{idp_base}/fail"),
            "secret": webhook_secret,
            "events": ["webhook.test"],
            "format": "json"
        }))
        .send()
        .await
        .expect("create failing webhook")
        .json()
        .await
        .expect("create failing webhook json");
    let hook_fail_id = hook_fail["id"].as_str().expect("hook fail id").to_string();
    let hook_chat: Value = client
        .post(format!("{base}/api/v4/webhooks"))
        .json(&json!({
            "url": format!("{idp_base}/hook-chat"),
            "secret": webhook_secret,
            "events": ["webhook.test"],
            "format": "chat"
        }))
        .send()
        .await
        .expect("create chat webhook")
        .json()
        .await
        .expect("create chat webhook json");
    let hook_chat_id = hook_chat["id"].as_str().expect("hook chat id").to_string();

    let test_result: Value = client
        .post(format!("{base}/api/v4/webhooks/{hook_ok_id}/test"))
        .send()
        .await
        .expect("test ok webhook")
        .json()
        .await
        .expect("test ok webhook json");
    // The 1s retry pump may race the synchronous attempt (last writer
    // wins) — if the response is not yet delivered, poll the LEDGER
    // for the delivered row instead of firing more test events.
    let mut ok_delivered = test_result["status"] == "delivered";
    for _ in 0..8 {
        if ok_delivered {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let ledger: Value = client
            .get(format!("{base}/api/v4/webhooks/{hook_ok_id}/deliveries"))
            .send()
            .await
            .expect("ok deliveries")
            .json()
            .await
            .expect("ok deliveries json");
        ok_delivered = ledger["items"]
            .as_array()
            .map(|items| items.iter().any(|d| d["status"] == "delivered"))
            .unwrap_or(false);
    }
    assert!(
        ok_delivered,
        "ok webhook delivered: {}",
        serde_json::to_string_pretty(&test_result).unwrap_or_default()
    );
    assert!(test_result["responseCode"]
        .as_i64()
        .map(|c| (200..300).contains(&c))
        .unwrap_or(false));

    // The receiver verifies the HMAC: sha256 over "{ts}.{body}".
    {
        let log = receiver_log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let hit = log
            .iter()
            .find(|(p, s, _, _)| p == "/hook-ok" && !s.is_empty());
        let (path, sig, body, lbap_ts) = hit.expect("webhook received at the endpoint");
        assert_eq!(path, "/hook-ok");
        // The signing input is the HEADER timestamp (unix seconds) over
        // the exact bytes on the wire.
        assert!(!lbap_ts.is_empty(), "X-LBAP-Timestamp present");
        let expected = api_server::webhooks::signature(webhook_secret, lbap_ts, body);
        assert_eq!(*sig, expected, "HMAC signature verified at the receiver");
    }
    // The failing webhook schedules an exponential retry.
    let test_result: Value = client
        .post(format!("{base}/api/v4/webhooks/{hook_fail_id}/test"))
        .send()
        .await
        .expect("test failing webhook")
        .json()
        .await
        .expect("test failing webhook json");
    assert_eq!(
        test_result["status"],
        "failed",
        "5xx schedules a retry: {}",
        serde_json::to_string_pretty(&test_result).unwrap_or_default()
    );
    assert!(
        test_result["attempts"].as_i64().unwrap_or(0) >= 1,
        "attempted: {test_result}"
    );
    // A failed (not DLQ) attempt carries a scheduled retry; a DLQ'd one
    // proves the whole backoff pipeline ran. Either is honest behavior —
    // the terminal one is only possible if retries already exhausted.
    let terminal_or_retry =
        test_result["nextAttemptAt"].is_string() || test_result["status"] == "dlq";
    assert!(terminal_or_retry, "retry scheduled or DLQ: {test_result}");
    // The chat bridge received a text-shaped payload.
    let test_result: Value = client
        .post(format!("{base}/api/v4/webhooks/{hook_chat_id}/test"))
        .send()
        .await
        .expect("test chat webhook")
        .json()
        .await
        .expect("test chat webhook json");
    assert_eq!(test_result["status"], "delivered");
    {
        let log = receiver_log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let chat_body = log
            .iter()
            .find(|(p, _, _, _)| p == "/hook-chat")
            .map(|(_, _, b, _)| b.clone());
        let body = chat_body.expect("chat webhook received");
        let parsed: Value = serde_json::from_str(&body).expect("chat payload json");
        assert!(
            parsed["text"]
                .as_str()
                .map(|t| t.contains("LBAP webhook.test"))
                .unwrap_or(false),
            "chat bridge text shape: {body}"
        );
    }
    // The delivery ledger is queryable.
    let deliveries: Value = client
        .get(format!("{base}/api/v4/webhooks/{hook_fail_id}/deliveries"))
        .send()
        .await
        .expect("deliveries")
        .json()
        .await
        .expect("deliveries json");
    assert!(
        deliveries["items"]
            .as_array()
            .expect("items")
            .iter()
            .any(|d| d["status"] == "failed"),
        "delivery ledger shows the failed attempt"
    );
    eprintln!("[m7] signed webhook leg complete");

    // M7-08 (ADR-063): the built UI is served at / with SPA fallback.
    let home = client
        .get(format!("{base}/"))
        .send()
        .await
        .expect("ui home")
        .text()
        .await
        .expect("ui home text");
    assert!(home.contains("<main id="), "index.html served at /");
    assert!(
        home.contains("assets/index-"),
        "the built bundle is referenced"
    );
    let spa = client
        .get(format!("{base}/overview"))
        .send()
        .await
        .expect("spa fallback")
        .text()
        .await
        .expect("spa fallback text");
    assert!(
        spa.contains("<main id="),
        "client-side routes render index.html"
    );
    let missing_asset = client
        .get(format!("{base}/assets/definitely-missing.js"))
        .send()
        .await
        .expect("missing asset")
        .status();
    assert_eq!(
        missing_asset,
        axum::http::StatusCode::NOT_FOUND,
        "missing assets are honest 404s"
    );
    let api_404 = client
        .get(format!("{base}/api/v4/definitely-not-a-route"))
        .send()
        .await
        .expect("api 404")
        .status();
    assert_eq!(
        api_404,
        axum::http::StatusCode::NOT_FOUND,
        "API paths stay honest 404s (never index.html)"
    );
    eprintln!("[m7] static UI serving leg complete");

    // M7-07: the stealth descriptor is HONEST — stock kind, no
    // stealth-patch claims, the not-a-fork note.
    let stealth: Value = client
        .get(format!("{base}/api/v4/stealth"))
        .send()
        .await
        .expect("stealth status")
        .json()
        .await
        .expect("stealth status json");
    assert_eq!(
        stealth["kind"], "stock",
        "default backend is stock: {stealth}"
    );
    assert_eq!(stealth["origin"], "stock-chromium");
    let caps = stealth["capabilities"].as_array().expect("caps");
    assert!(
        caps.iter().any(|c| c == "no-stealth-patches"),
        "honest caps: {caps:?}"
    );
    assert!(stealth["honestNote"]
        .as_str()
        .map(|n| n.contains("not a stealth fork"))
        .unwrap_or(false));
    eprintln!("[m7] stealth descriptor leg complete");

    // Cleanup: stop EVERY session (legs 1/2 auto-launched trees; a test
    // must never leave a browser behind on a shared machine).
    let sessions: Value = client
        .get(format!("{base}/api/v4/browsers?pageSize=100"))
        .send()
        .await
        .expect("list sessions for cleanup")
        .json()
        .await
        .expect("list json");
    for item in sessions["items"].as_array().cloned().unwrap_or_default() {
        let sid = item["id"].as_str().unwrap_or_default().to_string();
        if sid.is_empty() {
            continue;
        }
        let _ = client
            .patch(format!("{base}/api/v4/browsers/{sid}"))
            .json(&json!({"action": "stop"}))
            .send()
            .await;
    }
}
