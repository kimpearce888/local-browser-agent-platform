//! M2-08b (ADR-032) integration tests: the dual-era MCP server against a
//! REAL api-server over real HTTP.
//!
//! Layers:
//! 1. Raw stateless HTTP: `server/discover` and `tools/call` POSTs to
//!    `/mcp` (SEP-2243 routing headers), bearer-token enforcement.
//! 2. Real rmcp CLIENT (initialize handshake -> negotiated 2026-07-28)
//!    driving tools/list + tools/call + MRTR resume through the same
//!    dispatch path the CLI uses.
//! 3. stdio process e2e: the actual `mcp-cli --stdio` binary answers an
//!    initialize + tools/list on stdin/stdout.
//! 4. Unit: tool registry shape and argument coercion.

use std::sync::OnceLock;

static SERVER: OnceLock<String> = OnceLock::new();

/// One shared REAL api-server for the whole test binary (same seam as the
/// CLI tests: spawn_serve on 127.0.0.1:0 with a tempdir data root).
fn api_base() -> String {
    SERVER
        .get_or_init(|| {
            let dir = tempfile::tempdir().expect("tempdir");
            let root = dir.path().to_path_buf();
            std::mem::forget(dir);
            std::env::set_var("LBAP_DATA_DIR", &root);

            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .build()
                    .expect("runtime");
                let addr: std::net::SocketAddr = "127.0.0.1:0".parse().expect("addr");
                let bound = rt
                    .block_on(api_server::spawn_serve(addr))
                    .expect("spawn_serve");
                tx.send(bound).expect("send bound");
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(3600));
                }
            });
            let bound = rx.recv().expect("server addr");
            format!("http://{bound}")
        })
        .clone()
}

static MCP_HTTP: OnceLock<String> = OnceLock::new();
static MCP_HTTP_TOKEN: &str = "test-mcp-token";
/// Every run id created through the MCP surface in this binary — the
/// MRTR membership set (tests create runs in parallel).
static MCP_RUNS: OnceLock<std::sync::Mutex<Vec<String>>> = OnceLock::new();

fn record_mcp_run(id: &str) {
    if !id.is_empty() {
        MCP_RUNS
            .get_or_init(std::sync::Mutex::default)
            .lock()
            .expect("runs mutex")
            .push(id.to_string());
    }
}

/// One shared MCP HTTP server (bearer-protected) for the whole binary.
fn mcp_http_url() -> String {
    MCP_HTTP
        .get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::channel();
            let base = api_base();
            std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .build()
                    .expect("runtime");
                rt.block_on(async move {
                    let router = mcp_cli::mcp::http_router(&base, Some(MCP_HTTP_TOKEN.to_string()));
                    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                        .await
                        .expect("bind");
                    let bound = listener.local_addr().expect("local addr");
                    tx.send(bound).expect("send");
                    axum::serve(listener, router).await.expect("serve mcp");
                });
            });
            let bound = rx.recv().expect("mcp addr");
            format!("http://{bound}/mcp")
        })
        .clone()
}

fn post_json_str(
    body: serde_json::Value,
    headers: &[(&str, String)],
    token: Option<&str>,
) -> (u16, serde_json::Value) {
    let client = reqwest::blocking::Client::new();
    let mut builder = client
        .post(mcp_http_url())
        .header("content-type", "application/json")
        // Streamable HTTP requires both content types in Accept.
        .header("accept", "application/json, text/event-stream")
        .json(&body);
    for (k, v) in headers {
        builder = builder.header(*k, v);
    }
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let response = builder.send().expect("http");
    let status = response.status().as_u16();
    let value: serde_json::Value = response.json().expect("json body");
    (status, value)
}

/// The 2026-07-28 draft requires per-request `_meta` (SEP-2575) on every
/// stateless POST plus the `MCP-Protocol-Version` header.
fn stateless_meta() -> serde_json::Value {
    serde_json::json!({
        "_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {}
        }
    })
}

/// SEP-2575 meta merged into tool-call params (name/arguments at top level).
fn stateless_call_params(name: &str, args: serde_json::Value) -> serde_json::Value {
    let mut params = stateless_meta();
    let obj = params.as_object_mut().expect("meta object");
    obj.insert("name".to_string(), serde_json::json!(name));
    obj.insert("arguments".to_string(), args);
    params
}

fn stateless_headers(method: &'static str, name: &'static str) -> Vec<(&'static str, String)> {
    vec![
        ("Mcp-Method", method.to_string()),
        ("Mcp-Name", name.to_string()),
        ("MCP-Protocol-Version", "2026-07-28".to_string()),
    ]
}

// ---- 1. raw stateless HTTP ---------------------------------------------------

#[test]
fn stateless_discover_advertises_both_psd_eras() {
    let (status, doc) = post_json_str(
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"server/discover","params":stateless_meta()}),
        &stateless_headers("server/discover", ""),
        Some(MCP_HTTP_TOKEN),
    );
    assert_eq!(status, 200, "{doc}");
    let result = &doc["result"];
    let versions: Vec<&str> = result["supportedVersions"]
        .as_array()
        .expect("supportedVersions")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(versions.contains(&"2026-07-28"), "{versions:?}");
    assert!(versions.contains(&"2025-11-25"), "{versions:?}");
    assert!(result["capabilities"]["tools"].is_object(), "{result}");
    // Stateless discover responses carry a freshness contract.
    assert!(result["ttlMs"].is_u64(), "{result}");
    let server = &result["_meta"]["io.modelcontextprotocol/serverInfo"];
    assert_eq!(server["name"], "lbap-mcp", "{result}");
}

#[test]
fn stateless_tools_call_drives_the_real_control_plane() {
    let (status, doc) = post_json_str(
        serde_json::json!({
            "jsonrpc":"2.0","id":2,"method":"tools/call",
            "params": stateless_call_params("lbap_create_run", serde_json::json!({"task":"mcp stateless run"}))
        }),
        &stateless_headers("tools/call", "lbap_create_run"),
        Some(MCP_HTTP_TOKEN),
    );
    assert_eq!(status, 200, "{doc}");
    let result = &doc["result"];
    // Structured content carries the raw control-plane JSON.
    assert_eq!(result["structuredContent"]["status"], "queued", "{doc}");
    record_mcp_run(result["structuredContent"]["id"].as_str().unwrap_or(""));
    // The text block mirrors it for text-only clients.
    let text = result["content"][0]["text"].as_str().expect("text");
    assert!(text.contains("sessionId"), "{text}");
}

#[test]
fn unknown_tool_is_protocol_error_not_tool_error() {
    let (status, doc) = post_json_str(
        serde_json::json!({
            "jsonrpc":"2.0","id":3,"method":"tools/call",
            "params": stateless_call_params("lbap_nope", serde_json::json!({}))
        }),
        &stateless_headers("tools/call", "lbap_nope"),
        Some(MCP_HTTP_TOKEN),
    );
    // rmcp maps McpError onto a 4xx HTTP status; the protocol contract is
    // the JSON-RPC body, so assert the error code there.
    assert!((200..500).contains(&status), "{doc}");
    assert_eq!(doc["error"]["code"], -32601, "{doc}");
}

#[test]
fn bearer_token_is_enforced_on_http() {
    let body = serde_json::json!({"jsonrpc":"2.0","id":1,"method":"server/discover","params":stateless_meta()});
    let headers = stateless_headers("server/discover", "");
    let (status, _) = post_json_str(body.clone(), &headers, None);
    assert_eq!(status, 401, "missing token must be 401");
    let (status, _) = post_json_str(body.clone(), &headers, Some("wrong-token"));
    assert_eq!(status, 401, "wrong token must be 401");
    let (status, _) = post_json_str(body, &headers, Some(MCP_HTTP_TOKEN));
    assert_eq!(status, 200, "correct token passes");
}

// ---- 2. real rmcp client (handshake -> 2026-07-28) ------------------------------

async fn connect_client() -> rmcp::service::RunningService<rmcp::RoleClient, ()> {
    use rmcp::service::serve_client_with_lifecycle;
    use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;

    // `()` is the bare ClientHandler: a client that only drives the peer.
    // The transport adds the Bearer prefix itself.
    let mut config =
        StreamableHttpClientTransportConfig::with_uri(mcp_http_url()).auth_header(MCP_HTTP_TOKEN);
    // The 2026-07-28 server is stateless (no session id) — the transport
    // must accept that.
    config.allow_stateless = true;
    let worker = rmcp::transport::streamable_http_client::StreamableHttpClientWorker::new(
        reqwest::Client::default(),
        config,
    );
    let transport = rmcp::transport::StreamableHttpClientTransport::spawn(worker);
    serve_client_with_lifecycle(
        (),
        transport,
        rmcp::service::ClientLifecycleMode::Discover {
            preferred_versions: vec![rmcp::model::ProtocolVersion::V_2026_07_28],
        },
    )
    .await
    .expect("client discover handshake")
}

#[tokio::test(flavor = "multi_thread")]
async fn rmcp_client_discover_mode_drives_tools_with_mrtr_resume() {
    let client = connect_client().await;

    // The negotiated peer reports the PSD eras.
    let info = client.peer_info().expect("server info");
    assert_eq!(
        info.protocol_version.as_str(),
        "2026-07-28",
        "client+server negotiate the newest era"
    );

    let tools = client.peer().list_all_tools().await.expect("tools");
    assert!(tools.len() >= 20, "full registry, got {}", tools.len());
    assert!(tools.iter().any(|t| t.name.as_ref() == "lbap_create_run"));

    // Create a run through MCP and get the durable result fields back.
    let result = client
        .peer()
        .call_tool(
            rmcp::model::CallToolRequestParams::new("lbap_create_run").with_arguments(
                serde_json::json!({"task": "from the rmcp client", "idempotencyKey": "mcp-key-1"})
                    .as_object()
                    .cloned()
                    .expect("obj"),
            ),
        )
        .await
        .expect("call");
    assert!(!result.is_error.unwrap_or(false), "{result:?}");
    let structured = result.structured_content.expect("structured");
    let run_id = structured["id"].as_str().expect("run id").to_string();
    record_mcp_run(&run_id);
    assert_eq!(structured["status"], "queued");

    // MRTR: the server recorded the run; a stateless client can re-attach.
    let resume = client
        .peer()
        .call_tool(rmcp::model::CallToolRequestParams::new("lbap_resume"))
        .await
        .expect("resume");
    let resume_doc = resume.structured_content.expect("resume doc");
    assert_eq!(resume_doc["resumed"], true);
    // MRTR is "most recently used" across the WHOLE shared router, and
    // tests in this binary create runs in parallel — so the honest
    // assertion is membership in the set of runs this binary created via
    // MCP, not equality with this test's own run.
    let resumed_id = resume_doc["runId"].as_str().unwrap_or("").to_string();
    let recorded = {
        let guard = MCP_RUNS
            .get_or_init(std::sync::Mutex::default)
            .lock()
            .expect("runs mutex");
        guard.contains(&resumed_id)
    };
    assert!(
        recorded,
        "resume must return a run this binary created: {resumed_id}"
    );

    // A plain read-model tool round-trips too.
    let events = client
        .peer()
        .call_tool(
            rmcp::model::CallToolRequestParams::new("lbap_run_events").with_arguments(
                serde_json::json!({"id": run_id.as_str()})
                    .as_object()
                    .cloned()
                    .unwrap(),
            ),
        )
        .await
        .expect("events");
    assert!(events.structured_content.is_some(), "{events:?}");

    // Tool-level failures come back as isError results with honest JSON.
    let bad = connect_client()
        .await
        .peer()
        .call_tool(
            rmcp::model::CallToolRequestParams::new("lbap_get_run").with_arguments(
                serde_json::json!({"id": "not-a-lbap-id"})
                    .as_object()
                    .cloned()
                    .unwrap(),
            ),
        )
        .await
        .expect("bad call is still a result");
    assert_eq!(bad.is_error, Some(true), "{bad:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn rmcp_client_coercion_errors_are_tool_level_not_panics() {
    let bad = connect_client()
        .await
        .peer()
        .call_tool(
            rmcp::model::CallToolRequestParams::new("lbap_get_run")
                .with_arguments(serde_json::json!({"id": 42}).as_object().cloned().unwrap()),
        )
        .await
        .expect("coercion failure is a result");
    assert_eq!(bad.is_error, Some(true));
    let text = match bad.content.first().expect("text block") {
        rmcp::model::ContentBlock::Text(t) => t.text.clone(),
        _ => panic!("expected text"),
    };
    assert!(text.contains("must be a string"), "{text}");
}

// ---- 3. stdio process e2e --------------------------------------------------------

#[test]
fn stdio_binary_answers_legacy_initialize_and_tools_list() {
    let bin = env!("CARGO_BIN_EXE_mcp-cli");
    let mut child = std::process::Command::new(bin)
        .arg("--stdio")
        .arg("--base-url")
        .arg(api_base())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("spawn mcp-cli --stdio");

    let mut stdin = child.stdin.take().expect("stdin");
    let mut stdout = child.stdout.take().expect("stdout");

    // Legacy-era initialize (2025-11-25): rmcp negotiates it over stdio.
    let init = serde_json::json!({
        "jsonrpc":"2.0","id":1,"method":"initialize",
        "params":{"protocolVersion":"2025-11-25","capabilities":{},
                  "clientInfo":{"name":"stdio-test","version":"0"}}
    });
    use std::io::Write as _;
    writeln!(stdin, "{init}").expect("write init");
    stdin.flush().unwrap();

    let mut line = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(&mut stdout), &mut line)
        .expect("read init response");
    let doc: serde_json::Value = serde_json::from_str(line.trim()).expect("json response");
    assert_eq!(doc["result"]["protocolVersion"], "2025-11-25", "{doc}");
    assert_eq!(doc["result"]["serverInfo"]["name"], "lbap-mcp");

    // tools/list on the negotiated legacy session.
    let list = serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}});
    writeln!(stdin, "{list}").expect("write list");
    let mut line = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(&mut stdout), &mut line)
        .expect("read tools response");
    let doc: serde_json::Value = serde_json::from_str(line.trim()).expect("json response");
    let tools = doc["result"]["tools"].as_array().expect("tools array");
    assert!(tools.len() >= 20, "{}", tools.len());

    // A real tool call over stdio against the shared api-server.
    let call = serde_json::json!({
        "jsonrpc":"2.0","id":3,"method":"tools/call",
        "params":{"name":"lbap_create_run","arguments":{"task":"stdio era task"}}
    });
    writeln!(stdin, "{call}").expect("write call");
    let mut line = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(&mut stdout), &mut line)
        .expect("read call response");
    let doc: serde_json::Value = serde_json::from_str(line.trim()).expect("json response");
    let text = doc["result"]["content"][0]["text"].as_str().expect("text");
    assert!(
        text.contains("stdio era task") || text.contains("sessionId"),
        "{text}"
    );
    // The stdio era writes the raw control-plane JSON in the text block;
    // record the run for the MRTR membership set.
    if let Ok(created) = serde_json::from_str::<serde_json::Value>(text) {
        if let Some(id) = created["id"].as_str() {
            record_mcp_run(id);
        }
    }

    let _ = child.kill();
    let _ = child.wait();
}

// ---- 4. unit: registry + coercion --------------------------------------------------

#[test]
fn tool_registry_is_consistent() {
    for spec in mcp_cli::mcp::tool_specs() {
        assert!(spec.name.starts_with("lbap_"), "{}", spec.name);
        assert!(!spec.description.is_empty());
        let schema = spec.schema.as_object().expect("schema object");
        assert_eq!(schema["type"], "object", "{}", spec.name);
        assert!(schema["properties"].is_object(), "{}", spec.name);
    }
}

#[test]
fn command_for_rejects_wrong_argument_types() {
    let args = serde_json::json!({"id": 42}).as_object().cloned().unwrap();
    let err = mcp_cli::mcp::command_for("lbap_get_run", &args).expect_err("usage error");
    assert!(matches!(err, mcp_cli::CliError::Usage(_)));
    let missing = serde_json::json!({}).as_object().cloned().unwrap();
    let err = mcp_cli::mcp::command_for("lbap_get_run", &missing).expect_err("missing id");
    assert!(err.to_json()["error"]
        .as_str()
        .unwrap_or("")
        .contains("missing required argument 'id'"));
}

// ---- 3. legacy 2025-11-25 wire e2e (ADR-055, M6-04) --------------------------
//
// PSD §3.5's second era had unit tests only. This behaves like a real
// 2025-11-25 client over native HTTP: session header issued on
// initialize, every follow-up carries it, tools run through the REAL
// control plane, and a session-less follow-up is refused.

/// POST that returns the raw pieces the legacy handshake needs: status,
/// the `Mcp-Session-Id` response header, and the body TEXT (the reply
/// may be JSON or an SSE stream — the JSON-RPC content is the contract).
fn post_raw(body: serde_json::Value, session: Option<&str>) -> (u16, Option<String>, String) {
    let client = reqwest::blocking::Client::new();
    let mut builder = client
        .post(mcp_http_url())
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("authorization", format!("Bearer {MCP_HTTP_TOKEN}"))
        .json(&body);
    if let Some(s) = session {
        builder = builder.header("Mcp-Session-Id", s);
    }
    let response = builder.send().expect("http");
    let status = response.status().as_u16();
    let session_header = response
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(String::from);
    (status, session_header, response.text().expect("body text"))
}

/// The reply body may be plain JSON or SSE-framed (`data: {json}` lines).
/// Return the FIRST JSON-RPC object either way — the contract is the
/// JSON-RPC content, never the framing.
fn rpc_payload(body_text: &str) -> serde_json::Value {
    if let Ok(doc) = serde_json::from_str::<serde_json::Value>(body_text) {
        return doc;
    }
    for line in body_text.lines() {
        let line = line.trim();
        if let Some(data) = line.strip_prefix("data:") {
            if let Ok(doc) = serde_json::from_str::<serde_json::Value>(data.trim()) {
                return doc;
            }
        }
    }
    panic!("no JSON-RPC payload in body: {body_text:.200}");
}

#[test]
fn legacy_2025_client_gets_sessions_and_drives_tools() {
    // (1) Handshake: protocolVersion in the BODY (legacy clients do not
    //     send the stateless MCP-Protocol-Version header).
    let (status, session, body_text) = post_raw(
        serde_json::json!({
            "jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{
                "protocolVersion":"2025-11-25",
                "capabilities":{},
                "clientInfo":{"name":"legacy-wire-e2e","version":"0"}
            }
        }),
        None,
    );
    assert_eq!(status, 200, "{body_text:.400}");
    let session = session.expect("legacy initialize MUST issue Mcp-Session-Id");
    let doc = rpc_payload(&body_text);
    assert_eq!(
        doc["result"]["protocolVersion"], "2025-11-25",
        "the server must echo the negotiated legacy version: {doc}"
    );

    // (2) Initialized notification under the session.
    let (status, _, body_text) = post_raw(
        serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        Some(&session),
    );
    assert!(
        (200..300).contains(&status),
        "initialized notification: {status} {body_text:.200}"
    );

    // (3) tools/list under the session -> the REAL registry.
    let (status, _, body_text) = post_raw(
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        Some(&session),
    );
    assert_eq!(status, 200, "{body_text:.400}");
    let doc = rpc_payload(&body_text);
    let names: Vec<&str> = doc["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names.contains(&"lbap_create_run"), "{names:?}");

    // (4) tools/call under the session REALLY creates a run.
    let (status, _, body_text) = post_raw(
        serde_json::json!({
            "jsonrpc":"2.0","id":3,"method":"tools/call",
            "params":{"name":"lbap_create_run","arguments":{"task":"legacy wire e2e run"}}
        }),
        Some(&session),
    );
    assert_eq!(status, 200, "{body_text:.400}");
    let doc = rpc_payload(&body_text);
    assert_eq!(
        doc["result"]["structuredContent"]["status"], "queued",
        "{doc}"
    );
    record_mcp_run(
        doc["result"]["structuredContent"]["id"]
            .as_str()
            .unwrap_or(""),
    );

    // (5) Sessions are NOT optional on the legacy path.
    let (status, _, body_text) = post_raw(
        serde_json::json!({"jsonrpc":"2.0","id":4,"method":"tools/list"}),
        None,
    );
    assert_ne!(
        status, 200,
        "a session-less legacy follow-up must be refused: {status} {body_text:.200}"
    );
}
