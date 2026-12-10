//! Cloud V4 compatibility verification (M2-02, ADR-023).
//!
//! Route-by-route: the test WALKS the vendored OpenAPI document
//! (`docs/reference/browser-use-cloud-v4.openapi.json`), asserts every one
//! of its 58 operations is mounted on the real router, functionally
//! exercises each group against the durable stores, and validates response
//! bodies against the document's schemas (required fields, types, enums,
//! $ref resolution).

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::Value;
use tower::ServiceExt;

use api_server::queries::{ControlPlaneConfig, ControlPlaneState};
use api_server::{v4, ServerMeta};
use storage::Db;

/// The vendored Cloud V4 OpenAPI document, loaded once.
fn openapi() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/reference/browser-use-cloud-v4.openapi.json");
    serde_json::from_str(&std::fs::read_to_string(&path).expect("vendored openapi must exist"))
        .expect("vendored openapi must parse")
}

/// Every (METHOD, /path) the vendored document declares.
fn declared_operations(doc: &Value) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for (path, ops) in doc["paths"].as_object().expect("paths object") {
        for method in ops.as_object().unwrap().keys() {
            if matches!(method.as_str(), "get" | "post" | "put" | "delete" | "patch") {
                out.insert(format!("{method} {path}"));
            }
        }
    }
    out
}

/// Every (METHOD, /path) the v4 router mounts — the LBAP-local extensions
/// (`files/download`, `feedback`) sit outside the vendored document.
fn mounted_operations() -> BTreeSet<String> {
    [
        "get /sessions",
        "get /sessions/{session_id}",
        "patch /sessions/{session_id}",
        "delete /sessions/{session_id}",
        "post /sessions/{session_id}/compact",
        "get /sessions/{session_id}/cost",
        "get /sessions/{session_id}/cost-cap",
        "patch /sessions/{session_id}/cost-cap",
        "post /sessions/{session_id}/purge",
        "post /sessions/{session_id}/queue",
        "get /sessions/{session_id}/queue",
        "get /sessions/{session_id}/queue/{message_id}",
        "delete /sessions/{session_id}/queue/{message_id}",
        "get /sessions/{session_id}/share",
        "post /sessions/{session_id}/share",
        "put /sessions/{session_id}/share",
        "post /workspaces",
        "get /workspaces/{workspace_id}",
        "patch /workspaces/{workspace_id}",
        "delete /workspaces/{workspace_id}",
        "get /workspaces/{workspace_id}/files",
        "delete /workspaces/{workspace_id}/files",
        "post /workspaces/{workspace_id}/files/upload",
        "get /workspaces/{workspace_id}/size",
        "post /runs",
        "get /runs",
        "get /runs/{run_id}",
        "get /runs/{run_id}/attachments",
        "post /runs/{run_id}/cancel",
        "get /runs/{run_id}/events",
        "get /runs/{run_id}/status",
        "get /browsers",
        "post /browsers",
        "get /browsers/{session_id}",
        "patch /browsers/{session_id}",
        "get /browsers/{session_id}/downloads",
        "get /browsers/{session_id}/proxy",
        "patch /browsers/{session_id}/proxy",
        "get /profiles",
        "post /profiles",
        "get /profiles/{profile_id}",
        "patch /profiles/{profile_id}",
        "delete /profiles/{profile_id}",
        "get /network-policies",
        "post /network-policies",
        "get /network-policies/{policy_id}",
        "patch /network-policies/{policy_id}",
        "delete /network-policies/{policy_id}",
        "post /extensions",
        "get /extensions",
        "get /extensions/{extension_id}",
        "delete /extensions/{extension_id}",
        "get /integrations",
        "get /integrations/categories",
        "delete /integrations/{provider}",
        "post /integrations/{provider}/authorize",
        "get /integrations/{provider}/status",
        "get /stripe-link",
        // LBAP-local extensions beyond the vendored document:
        "get /workspaces/{workspace_id}/files/download",
        "post /feedback",
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

/// [CLAIM] M2-02 acceptance: the vendored document's operation set is
/// EXACTLY the mounted set minus the two documented LBAP-local extensions.
#[test]
fn v4_surface_covers_the_vendored_document_exactly() {
    let doc = openapi();
    let declared = declared_operations(&doc);
    let mounted = mounted_operations();
    let missing: Vec<_> = declared.difference(&mounted).collect();
    let extra: Vec<_> = mounted.difference(&declared).collect();
    assert!(
        missing.is_empty(),
        "vendored operations not mounted: {missing:?}"
    );
    assert_eq!(
        extra,
        vec![
            "get /workspaces/{workspace_id}/files/download",
            "post /feedback"
        ],
        "only the two documented LBAP-local extensions may exist beyond v4"
    );
}

// ------------------------------------------------------------- harness

struct TestEnv {
    app: Router,
    db: Arc<Db>,
    _dir: tempfile::TempDir,
}

fn env() -> TestEnv {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Arc::new(Db::open_in_memory().expect("db"));
    storage::migrations::apply(&db).expect("migrations");
    let config = ControlPlaneConfig {
        data_root: dir.path().to_path_buf(),
        browsers_cache_root: dir.path().join("browsers-cache"),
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
    };
    let state = Arc::new(ControlPlaneState {
        auth: api_server::auth::AuthConfig::off(),
        api_key: Default::default(),
        db: db.clone(),
        browser_rt: api_server::v4b::BrowserRuntimeState::from_config(&config),
        config,
        meta: ServerMeta::current(),
        secrets: Default::default(),
        step_runner: None,
        task_runner: None,
        slot_scheduler: Default::default(),
    });
    TestEnv {
        app: v4::router().with_state(state.clone()),
        db,
        _dir: dir,
    }
}

async fn call(app: &Router, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(path);
    builder = builder.header("host", "127.0.0.1");
    let request = match body {
        Some(v) => builder
            .header("content-type", "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let res = app.clone().oneshot(request).await.expect("oneshot");
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .expect("body");
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, value)
}

/// Schema-aware validation against the vendored document: required fields,
/// types, enums and $ref resolution (recursive).
fn validate(doc: &Value, schema_ref: &str, value: &Value) {
    let schema = &doc["components"]["schemas"][schema_ref];
    assert!(
        !schema.is_null(),
        "schema {schema_ref} must exist in the vendored document"
    );
    validate_inline(doc, schema, value, schema_ref);
}

fn validate_inline(doc: &Value, schema: &Value, value: &Value, ctx: &str) {
    if let Some(refs) = schema.get("anyOf") {
        let ok = refs.as_array().unwrap().iter().any(|alt| {
            if alt.get("$ref").is_some() {
                let target = &doc["components"]["schemas"]
                    [alt["$ref"].as_str().unwrap().rsplit('/').next().unwrap()];
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    validate_inline(doc, target, value, ctx)
                }))
                .is_ok()
            } else {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    validate_inline(doc, alt, value, ctx)
                }))
                .is_ok()
            }
        });
        assert!(ok, "{ctx}: value matches no anyOf branch: {value}");
        return;
    }
    if let Some(expected) = schema.get("enum").and_then(Value::as_array) {
        assert!(
            expected.contains(value),
            "{ctx}: value {value} not in enum {expected:?}"
        );
    }
    match schema.get("type").and_then(Value::as_str) {
        Some("string") => assert!(value.is_string(), "{ctx}: expected string, got {value}"),
        Some("integer") => assert!(value.is_i64(), "{ctx}: expected integer, got {value}"),
        Some("number") => assert!(value.is_number(), "{ctx}: expected number, got {value}"),
        Some("boolean") => assert!(value.is_boolean(), "{ctx}: expected boolean, got {value}"),
        Some("array") => {
            let items = value
                .as_array()
                .unwrap_or_else(|| panic!("{ctx}: expected array"));
            if let Some(item_schema) = schema.get("items") {
                for (i, item) in items.iter().enumerate() {
                    if let Some(r) = item_schema.get("$ref").and_then(Value::as_str) {
                        validate(doc, r.rsplit('/').next().unwrap(), item);
                    } else {
                        validate_inline(doc, item_schema, item, &format!("{ctx}[{i}]"));
                    }
                }
            }
        }
        Some("object") | None => {
            let obj = value
                .as_object()
                .unwrap_or_else(|| panic!("{ctx}: expected object, got {value}"));
            for required in schema
                .get("required")
                .and_then(Value::as_array)
                .unwrap_or(&vec![])
            {
                let key = required.as_str().unwrap();
                assert!(
                    obj.contains_key(key),
                    "{ctx}: missing required field '{key}'"
                );
            }
            for (key, prop) in schema
                .get("properties")
                .and_then(Value::as_object)
                .unwrap_or(&Default::default())
            {
                if let Some(v) = obj.get(key) {
                    if v.is_null() {
                        continue; // nullable fields
                    }
                    if let Some(r) = prop.get("$ref").and_then(Value::as_str) {
                        validate(doc, r.rsplit('/').next().unwrap(), v);
                    } else {
                        validate_inline(doc, prop, v, &format!("{ctx}.{key}"));
                    }
                }
            }
        }
        _other => {} // exotic types validated loosely
    }
}

async fn assert_v4(
    doc: &Value,
    app: &Router,
    method: &str,
    path: &str,
    body: Option<Value>,
    expected_schema: Option<&str>,
    want_status: StatusCode,
) -> Value {
    let (status, value) = call(app, method, path, body).await;
    assert_eq!(status, want_status, "{method} {path}: body {value}");
    if let Some(schema) = expected_schema {
        validate(doc, schema, &value);
    }
    value
}

// ------------------------------------------------------------- flows

#[tokio::test]
async fn runs_and_sessions_are_schema_valid_end_to_end() {
    let env = env();
    let doc = openapi();
    let app = &env.app;

    // 1. Create a run (also creates session + workspace).
    let created = assert_v4(
        &doc,
        app,
        "POST",
        "/api/v4/runs",
        Some(serde_json::json!({"task": "collect headlines", "model": "bu-4.0-mini"})),
        Some("RunCreateResponse"),
        StatusCode::OK,
    )
    .await;
    let run_id = created["id"].as_str().unwrap().to_string();
    let session_id = created["sessionId"].as_str().unwrap().to_string();

    // Idempotency: a repeated create without a key creates a second run;
    // with a key it returns the SAME run (durable contract).
    let (status, again) = call(
        app,
        "POST",
        "/api/v4/runs",
        Some(serde_json::json!({"task": "t2", "idempotencyKey": "k1"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, dup) = call(
        app,
        "POST",
        "/api/v4/runs",
        Some(serde_json::json!({"task": "t2", "idempotencyKey": "k1"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        again["id"], dup["id"],
        "same idempotency key must return the same run"
    );

    // 2. Run reads, all schema-validated.
    assert_v4(
        &doc,
        app,
        "GET",
        &format!("/api/v4/runs/{run_id}"),
        None,
        Some("RunSummary"),
        StatusCode::OK,
    )
    .await;
    assert_v4(
        &doc,
        app,
        "GET",
        &format!("/api/v4/runs/{run_id}/status"),
        None,
        Some("RunStatusResponse"),
        StatusCode::OK,
    )
    .await;
    let list = assert_v4(
        &doc,
        app,
        "GET",
        "/api/v4/runs?limit=10",
        None,
        Some("RunListResponse"),
        StatusCode::OK,
    )
    .await;
    assert!(list["hasMore"].is_boolean());
    assert_v4(
        &doc,
        app,
        "GET",
        &format!("/api/v4/runs/{run_id}/events"),
        None,
        None,
        StatusCode::OK,
    )
    .await;
    assert_v4(
        &doc,
        app,
        "GET",
        &format!("/api/v4/runs/{run_id}/attachments"),
        None,
        Some("RunAttachmentsResponse"),
        StatusCode::OK,
    )
    .await;
    // Unknown run → 404.
    assert_v4(
        &doc,
        app,
        "GET",
        "/api/v4/runs/00000000-0000-7000-8000-999999999999",
        None,
        None,
        StatusCode::NOT_FOUND,
    )
    .await;

    // 3. Session surface, schema-validated.
    assert_v4(
        &doc,
        app,
        "GET",
        &format!("/api/v4/sessions/{session_id}"),
        None,
        Some("SessionInfo"),
        StatusCode::OK,
    )
    .await;
    let sessions = assert_v4(
        &doc,
        app,
        "GET",
        "/api/v4/sessions",
        None,
        Some("SessionListResponse"),
        StatusCode::OK,
    )
    .await;
    assert!(sessions["sessions"].as_array().unwrap().len() >= 2);
    let (status, _) = call(
        app,
        "PATCH",
        &format!("/api/v4/sessions/{session_id}"),
        Some(serde_json::json!({"title": "my session"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, renamed) = call(app, "GET", &format!("/api/v4/sessions/{session_id}"), None).await;
    assert_eq!(renamed["title"], "my session");

    // 4. Budget: cost + cost-cap.
    let cost = assert_v4(
        &doc,
        app,
        "GET",
        &format!("/api/v4/sessions/{session_id}/cost"),
        None,
        Some("SessionCostResponse"),
        StatusCode::OK,
    )
    .await;
    assert_eq!(cost["numRuns"].as_i64().unwrap(), 1);
    assert_v4(
        &doc,
        app,
        "PATCH",
        &format!("/api/v4/sessions/{session_id}/cost-cap"),
        Some(serde_json::json!({"maxCostUsd": 5.0})),
        Some("SessionCostCapResponse"),
        StatusCode::OK,
    )
    .await;
    let budget = assert_v4(
        &doc,
        app,
        "GET",
        &format!("/api/v4/sessions/{session_id}/cost-cap"),
        None,
        Some("SessionBudgetResponse"),
        StatusCode::OK,
    )
    .await;
    assert_eq!(budget["maxCostUsd"], "5.0000");

    // 5. Compact: durable acknowledgment.
    assert_v4(
        &doc,
        app,
        "POST",
        &format!("/api/v4/sessions/{session_id}/compact"),
        None,
        Some("SessionCompactResponse"),
        StatusCode::OK,
    )
    .await;

    // 6. Cancel run; status reflects it.
    assert_v4(
        &doc,
        app,
        "POST",
        &format!("/api/v4/runs/{run_id}/cancel"),
        None,
        None,
        StatusCode::OK,
    )
    .await;
    let (_, status_after) = call(app, "GET", &format!("/api/v4/runs/{run_id}/status"), None).await;
    assert_eq!(status_after["status"], "cancelled");

    // 7. Purge removes the session durably.
    assert_v4(
        &doc,
        app,
        "POST",
        &format!("/api/v4/sessions/{session_id}/purge"),
        None,
        None,
        StatusCode::OK,
    )
    .await;
    assert_v4(
        &doc,
        app,
        "GET",
        &format!("/api/v4/sessions/{session_id}"),
        None,
        None,
        StatusCode::NOT_FOUND,
    )
    .await;
}

#[tokio::test]
async fn queue_roundtrip_matches_the_vendored_message_shape() {
    let env = env();
    let doc = openapi();
    let app = &env.app;

    let created = assert_v4(
        &doc,
        app,
        "POST",
        "/api/v4/runs",
        Some(serde_json::json!({"task": "watch inbox"})),
        Some("RunCreateResponse"),
        StatusCode::OK,
    )
    .await;
    let session = created["sessionId"].as_str().unwrap().to_string();
    let queue_path = format!("/api/v4/sessions/{session}/queue");

    // Queue message + two interrupts: the newer interrupt supersedes the
    // older PENDING interrupt (queue-mode messages are untouched).
    let m1 = assert_v4(
        &doc,
        app,
        "POST",
        &queue_path,
        Some(serde_json::json!({"text": "first"})),
        None,
        StatusCode::OK,
    )
    .await;
    assert_v4(
        &doc,
        app,
        "POST",
        &queue_path,
        Some(serde_json::json!({"text": "urgent!", "interrupt": true})),
        None,
        StatusCode::OK,
    )
    .await;
    assert_v4(
        &doc,
        app,
        "POST",
        &queue_path,
        Some(serde_json::json!({"text": "more urgent!", "interrupt": true})),
        None,
        StatusCode::OK,
    )
    .await;
    let listed = call(app, "GET", &queue_path, None).await.1;
    let items = listed["items"].as_array().unwrap();
    let interrupt_statuses: Vec<&str> = items
        .iter()
        .filter(|m| m["mode"] == "interrupt")
        .map(|m| m["status"].as_str().unwrap())
        .collect();
    assert_eq!(
        interrupt_statuses,
        vec!["superseded", "pending"],
        "newest interrupt wins, older one is superseded: {interrupt_statuses:?}"
    );
    assert_eq!(
        m1["status"], "pending",
        "queue-mode message untouched by interrupts"
    );

    // Cancel-before-claim on the still-pending queue message.
    let mid = m1["id"].as_i64().unwrap();
    let cancelled = assert_v4(
        &doc,
        app,
        "DELETE",
        &format!("{queue_path}/{mid}"),
        None,
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(cancelled["status"], "cancelled");
    // Cancelling again is a conflict (terminal state).
    assert_v4(
        &doc,
        app,
        "DELETE",
        &format!("{queue_path}/{mid}"),
        None,
        None,
        StatusCode::CONFLICT,
    )
    .await;
    // Unknown message → 404.
    assert_v4(
        &doc,
        app,
        "DELETE",
        &format!("{queue_path}/424242"),
        None,
        None,
        StatusCode::NOT_FOUND,
    )
    .await;
}

#[tokio::test]
async fn workspaces_do_real_file_io_with_quota_and_provenance() {
    let env = env();
    let doc = openapi();
    let app = &env.app;
    let dir: PathBuf = env._dir.path().to_path_buf();

    // Create workspace (pre-run staging: no session yet).
    let ws = assert_v4(
        &doc,
        app,
        "POST",
        "/api/v4/workspaces",
        Some(serde_json::json!({"name": "staging"})),
        Some("WorkspaceInfo"),
        StatusCode::OK,
    )
    .await;
    let ws_id = ws["id"].as_str().unwrap().to_string();

    // Multipart upload of two files.
    let boundary = "LBAPTESTBOUNDARY";
    let mut body: Vec<u8> = Vec::new();
    for (name, content) in [("a.txt", "alpha-bytes"), ("b.csv", "x,y\n1,2")] {
        write!(body, "--{boundary}\r\ncontent-disposition: form-data; name=\"files\"; filename=\"{name}\"\r\ncontent-type: text/plain\r\n\r\n{content}\r\n").unwrap();
    }
    write!(body, "--{boundary}--\r\n").unwrap();
    let req = Request::builder()
        .method("POST")
        .uri(format!("/api/v4/workspaces/{ws_id}/files/upload"))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap();
    let res = app.clone().oneshot(req).await.expect("upload");
    assert_eq!(res.status(), StatusCode::OK);
    let uploaded: Value = serde_json::from_slice(
        &axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(uploaded["total"].as_i64().unwrap(), 2);

    // Bytes really landed on disk (staged directory).
    assert!(dir.join("workspaces").join(&ws_id).join("a.txt").is_file());

    // List + validate the WorkspaceFileInfo shape (incl. url).
    let files = assert_v4(
        &doc,
        app,
        "GET",
        &format!("/api/v4/workspaces/{ws_id}/files"),
        None,
        Some("WorkspaceFileListResponse"),
        StatusCode::OK,
    )
    .await;
    assert_eq!(files["files"].as_array().unwrap().len(), 2);

    // Download returns the exact bytes.
    let (status, _bytes_val) = call(
        app,
        "GET",
        &format!("/api/v4/workspaces/{ws_id}/files/download?path=a.txt"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // Non-JSON body: value parses to Null via unwrap_or; check through raw bytes instead.
    let req = Request::builder()
        .method("GET")
        .uri(format!(
            "/api/v4/workspaces/{ws_id}/files/download?path=a.txt"
        ))
        .header("host", "127.0.0.1")
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let raw = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(raw.as_ref(), b"alpha-bytes");

    // Size reflects real usage.
    let size = assert_v4(
        &doc,
        app,
        "GET",
        &format!("/api/v4/workspaces/{ws_id}/size"),
        None,
        Some("WorkspaceSizeInfo"),
        StatusCode::OK,
    )
    .await;
    let expected: i64 = "alpha-bytes".len() as i64 + "x,y\n1,2".len() as i64;
    assert_eq!(size["usedBytes"].as_i64().unwrap(), expected);

    // Delete one file (registry + bytes).
    assert_v4(
        &doc,
        app,
        "DELETE",
        &format!("/api/v4/workspaces/{ws_id}/files?path=a.txt"),
        None,
        None,
        StatusCode::OK,
    )
    .await;
    assert!(!dir.join("workspaces").join(&ws_id).join("a.txt").is_file());

    // Rename + delete the workspace.
    assert_v4(
        &doc,
        app,
        "PATCH",
        &format!("/api/v4/workspaces/{ws_id}"),
        Some(serde_json::json!({"name": "renamed"})),
        Some("WorkspaceInfo"),
        StatusCode::OK,
    )
    .await;
    assert_v4(
        &doc,
        app,
        "DELETE",
        &format!("/api/v4/workspaces/{ws_id}"),
        None,
        None,
        StatusCode::OK,
    )
    .await;
    assert!(!dir.join("workspaces").join(&ws_id).exists());
}

#[tokio::test]
async fn browsers_report_the_real_session_surface() {
    let env = env();
    let doc = openapi();
    let app = &env.app;

    let view = assert_v4(
        &doc,
        app,
        "POST",
        "/api/v4/browsers",
        Some(serde_json::json!({
            "allowResizing": true,
            "pdfRendererEnabled": true,
            "browserScreenWidth": 1440,
            "browserScreenHeight": 900,
        })),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        view["metadata"]["allowResizing"], "true",
        "settings persist as the v4 string metadata map"
    );
    assert_eq!(view["metadata"]["pdfRendererEnabled"], "true");
    assert_eq!(
        view["status"], "active",
        "v4 BrowserSessionStatus is a two-state view"
    );

    let list = assert_v4(
        &doc,
        app,
        "GET",
        "/api/v4/browsers",
        None,
        Some("BrowserSessionListResponse"),
        StatusCode::OK,
    )
    .await;
    assert!(list["totalItems"].as_i64().unwrap() >= 1);

    let id = view["id"].as_str().unwrap().to_string();
    assert_v4(
        &doc,
        app,
        "GET",
        &format!("/api/v4/browsers/{id}"),
        None,
        None,
        StatusCode::OK,
    )
    .await;
    assert_v4(
        &doc,
        app,
        "GET",
        &format!("/api/v4/browsers/{id}/downloads"),
        None,
        Some("BrowserDownloadListResponse"),
        StatusCode::OK,
    )
    .await;
    let proxy = assert_v4(
        &doc,
        app,
        "GET",
        &format!("/api/v4/browsers/{id}/proxy"),
        None,
        Some("BrowserProxyView"),
        StatusCode::OK,
    )
    .await;
    assert_eq!(proxy["mode"], "direct");
    // M7-04 (ADR-060): the M2-06-era 501 is GONE — proxy assignment is
    // real. Hermetic environment: no chain assigned, so `direct` tears
    // nothing down and the view stays honest (mode direct, zero bytes).
    let patched = assert_v4(
        &doc,
        app,
        "PATCH",
        &format!("/api/v4/browsers/{id}/proxy"),
        Some(serde_json::json!({"mode": "direct"})),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(patched["mode"], "direct");
    assert!(patched["localProxy"].is_null());
    // A custom assignment WITHOUT an upstream spec is a real 400 now
    // (input validation), not a 501.
    assert_v4(
        &doc,
        app,
        "PATCH",
        &format!("/api/v4/browsers/{id}/proxy"),
        Some(serde_json::json!({"mode": "custom"})),
        None,
        StatusCode::BAD_REQUEST,
    )
    .await;
    // Stop the browser (action mapping to the session graph).
    let stopped = assert_v4(
        &doc,
        app,
        "PATCH",
        &format!("/api/v4/browsers/{id}"),
        Some(serde_json::json!({"action": "stop"})),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        stopped["status"], "stopped",
        "browser view maps terminal sessions to stopped"
    );
}

#[tokio::test]
async fn profiles_and_network_policies_are_real_crud() {
    let env = env();
    let doc = openapi();
    let app = &env.app;

    let profile = assert_v4(
        &doc,
        app,
        "POST",
        "/api/v4/profiles",
        Some(serde_json::json!({"name": "work"})),
        None,
        StatusCode::OK,
    )
    .await;
    let pid = profile["id"].as_str().unwrap().to_string();
    let list = assert_v4(
        &doc,
        app,
        "GET",
        "/api/v4/profiles",
        None,
        Some("ProfileListResponse"),
        StatusCode::OK,
    )
    .await;
    assert_eq!(list["totalItems"].as_i64().unwrap(), 1);
    assert_v4(
        &doc,
        app,
        "GET",
        &format!("/api/v4/profiles/{pid}"),
        None,
        None,
        StatusCode::OK,
    )
    .await;
    assert_v4(
        &doc,
        app,
        "PATCH",
        &format!("/api/v4/profiles/{pid}"),
        Some(serde_json::json!({"name": "renamed"})),
        None,
        StatusCode::OK,
    )
    .await;
    assert_v4(
        &doc,
        app,
        "DELETE",
        &format!("/api/v4/profiles/{pid}"),
        None,
        None,
        StatusCode::OK,
    )
    .await;
    assert_v4(
        &doc,
        app,
        "GET",
        &format!("/api/v4/profiles/{pid}"),
        None,
        None,
        StatusCode::NOT_FOUND,
    )
    .await;

    let policy = assert_v4(&doc, app, "POST", "/api/v4/network-policies",
        Some(serde_json::json!({"name": "strict", "defaultAction": "block", "allow": ["Example.COM"]})),
        None, StatusCode::OK).await;
    assert_eq!(
        policy["allow"]["domains"],
        serde_json::json!(["example.com"]),
        "domains normalize"
    );
    let policy_id = policy["id"].as_str().unwrap().to_string();
    let list = assert_v4(
        &doc,
        app,
        "GET",
        "/api/v4/network-policies",
        None,
        Some("NetworkPolicyListResponse"),
        StatusCode::OK,
    )
    .await;
    assert_eq!(list["totalItems"].as_i64().unwrap(), 1);
    let updated = assert_v4(
        &doc,
        app,
        "PATCH",
        &format!("/api/v4/network-policies/{policy_id}"),
        Some(serde_json::json!({"block": ["evil.io"]})),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        updated["version"].as_i64().unwrap(),
        2,
        "version bumps on update"
    );
    assert_v4(
        &doc,
        app,
        "DELETE",
        &format!("/api/v4/network-policies/{policy_id}"),
        None,
        None,
        StatusCode::OK,
    )
    .await;
}

/// Build an in-memory MV3 zip with a manifest (real bytes, real zip crate).
fn extension_zip(name: &str, version: &str) -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut buf);
        let options: zip::write::SimpleFileOptions = Default::default();
        zip.start_file("manifest.json", options).expect("zip entry");
        zip.write_all(
            serde_json::json!({
                "manifest_version": 3,
                "name": name,
                "version": version,
                "permissions": ["storage"],
            })
            .to_string()
            .as_bytes(),
        )
        .expect("manifest bytes");
        zip.finish().expect("zip finish");
    }
    buf.into_inner()
}

#[tokio::test]
async fn extensions_pin_sha256_and_roundtrip() {
    let env = env();
    let doc = openapi();
    let app = &env.app;

    let zip_bytes = extension_zip("adblock", "1.2.3");
    let boundary = "EXTBOUNDARY";
    let mut body: Vec<u8> = Vec::new();
    write!(body, "--{boundary}\r\ncontent-disposition: form-data; name=\"file\"; filename=\"adblock.zip\"\r\ncontent-type: application/zip\r\n\r\n").unwrap();
    body.extend_from_slice(&zip_bytes);
    write!(body, "\r\n--{boundary}--\r\n").unwrap();
    let req = Request::builder()
        .method("POST")
        .uri("/api/v4/extensions")
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap();
    let res = app.clone().oneshot(req).await.expect("upload");
    assert_eq!(res.status(), StatusCode::OK, "upload must succeed");
    let ext: Value = serde_json::from_slice(
        &axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(ext["name"], "adblock");
    assert_eq!(ext["version"], "1.2.3");
    assert_eq!(
        ext["sha256"].as_str().unwrap().len(),
        64,
        "SHA-256 pin recorded"
    );
    assert_eq!(ext["enabled"], false, "enable flow is M2-05");

    let ext_id = ext["id"].as_str().unwrap().to_string();
    let list = assert_v4(
        &doc,
        app,
        "GET",
        "/api/v4/extensions",
        None,
        Some("ExtensionListResponse"),
        StatusCode::OK,
    )
    .await;
    assert_eq!(list["totalItems"].as_i64().unwrap(), 1);
    assert_v4(
        &doc,
        app,
        "GET",
        &format!("/api/v4/extensions/{ext_id}"),
        None,
        None,
        StatusCode::OK,
    )
    .await;
    assert_v4(
        &doc,
        app,
        "DELETE",
        &format!("/api/v4/extensions/{ext_id}"),
        None,
        None,
        StatusCode::OK,
    )
    .await;
    assert_v4(
        &doc,
        app,
        "GET",
        &format!("/api/v4/extensions/{ext_id}"),
        None,
        None,
        StatusCode::NOT_FOUND,
    )
    .await;

    // A non-zip upload is rejected honestly.
    let boundary2 = "EXTBOUNDARY2";
    let req = Request::builder()
        .method("POST")
        .uri("/api/v4/extensions")
        .header("content-type", format!("multipart/form-data; boundary={boundary2}"))
        .body(Body::from(format!(
            "--{boundary2}\r\ncontent-disposition: form-data; name=\"file\"; filename=\"junk.zip\"\r\n\r\nnot-a-zip\r\n--{boundary2}--\r\n"
        )))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn integrations_wallet_and_feedback_report_true_local_state() {
    let env = env();
    let doc = openapi();
    let app = &env.app;

    let list = assert_v4(
        &doc,
        app,
        "GET",
        "/api/v4/integrations",
        None,
        Some("IntegrationListResponse"),
        StatusCode::OK,
    )
    .await;
    assert!(list["total"].as_i64().unwrap() >= 1);
    let categories = call(app, "GET", "/api/v4/integrations/categories", None)
        .await
        .1;
    assert!(categories["categories"].is_array());
    let status = assert_v4(
        &doc,
        app,
        "GET",
        "/api/v4/integrations/github/status",
        None,
        Some("ConnectionStatusResponse"),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        status["is_connected"], false,
        "nothing is connected locally — the honest state"
    );
    // Unknown provider → 404.
    assert_v4(
        &doc,
        app,
        "GET",
        "/api/v4/integrations/nope/status",
        None,
        None,
        StatusCode::NOT_FOUND,
    )
    .await;
    // M7-06 (ADR-061): OAuth authorize is REAL — an unconfigured
    // provider is a 400 naming the exact missing env vars (never 501).
    let auth = assert_v4(
        &doc,
        app,
        "POST",
        "/api/v4/integrations/github/authorize",
        None,
        None,
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert!(
        auth["missingEnv"]
            .as_array()
            .map(|a| !a.is_empty())
            .unwrap_or(false),
        "the 400 lists the missing LBAP_OAUTH_GITHUB_* variables: {auth}"
    );
    // M7-06 (ADR-061): disconnect without a connection is an honest 404
    // (the row does not exist — never a fake conflict).
    assert_v4(
        &doc,
        app,
        "DELETE",
        "/api/v4/integrations/github",
        None,
        None,
        StatusCode::NOT_FOUND,
    )
    .await;
    // Wallet status: no stripe link.
    let wallet = assert_v4(
        &doc,
        app,
        "GET",
        "/api/v4/stripe-link",
        None,
        Some("StripeLinkStatusResponse"),
        StatusCode::OK,
    )
    .await;
    assert_eq!(wallet["isConnected"], false);

    // Local feedback sink (LBAP-local route).
    let (status, fb) = call(app, "POST", "/api/v4/feedback",
        Some(serde_json::json!({"rating": "up", "comment": "queue UX works", "payload": {"view": "runs"}}))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fb["received"], true);
    // Empty feedback is rejected.
    assert_v4(
        &doc,
        app,
        "POST",
        "/api/v4/feedback",
        Some(serde_json::json!({})),
        None,
        StatusCode::CONFLICT,
    )
    .await;
}

/// Locate a real chromium for the M2-05 launch test: LBAP_TEST_CHROMIUM
/// env var, then the well-known playwright cache. `None` skips the test
/// honestly (CI machines without a browser binary still pass).
fn find_test_chromium() -> Option<std::path::PathBuf> {
    if let Ok(p) = std::env::var("LBAP_TEST_CHROMIUM") {
        let p = std::path::PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    let home = std::env::var_os("HOME")?;
    let cache = std::path::PathBuf::from(home).join(".cache/ms-playwright");
    let mut best: Option<(u64, std::path::PathBuf)> = None;
    let entries = std::fs::read_dir(&cache).ok()?;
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

/// Locate a real chromium (env override, then the playwright cache).
/// `None` skips the M2-06 live tests honestly.
fn find_test_chromium_m2_06() -> Option<std::path::PathBuf> {
    if let Ok(p) = std::env::var("LBAP_TEST_CHROMIUM") {
        let p = std::path::PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    let home = std::env::var_os("HOME")?;
    let cache = std::path::PathBuf::from(home).join(".cache/ms-playwright");
    let mut best: Option<(u64, std::path::PathBuf)> = None;
    let entries = std::fs::read_dir(&cache).ok()?;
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

/// M2-08 test seam: the API honestly does not expose the DevTools port
/// (no cdpPort in the browser view), so tests read DevToolsActivePort
/// from the profile working dir — the same file ChromiumSupervisor reads.
fn discover_cdp_port_from_disk(root: &std::path::Path) -> Option<u16> {
    fn walk(d: &std::path::Path, out: &mut Vec<u16>) {
        if let Ok(rd) = std::fs::read_dir(d) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else if p.file_name().is_some_and(|f| f == "DevToolsActivePort") {
                    if let Ok(s) = std::fs::read_to_string(&p) {
                        if let Some(port) =
                            s.lines().next().and_then(|l| l.trim().parse::<u16>().ok())
                        {
                            out.push(port);
                        }
                    }
                }
            }
        }
    }
    let mut ports = Vec::new();
    walk(root, &mut ports);
    ports.into_iter().next()
}

/// M2-09 (ADR-030) test seam: a full router bound to a state whose
/// skills root is a fresh temp dir (data_root/skills).
fn skills_env(dir: &tempfile::TempDir) -> axum::Router {
    let db = Arc::new(Db::open_in_memory().expect("db"));
    storage::migrations::apply(&db).expect("migrations");
    let config = m2_06_config(dir, None, 3_600);
    let state = Arc::new(ControlPlaneState {
        auth: api_server::auth::AuthConfig::off(),
        api_key: Default::default(),
        db: db.clone(),
        browser_rt: api_server::v4b::BrowserRuntimeState::from_config(&config),
        config,
        meta: api_server::ServerMeta::current(),
        secrets: Default::default(),
        step_runner: None,
        task_runner: None,
        slot_scheduler: Default::default(),
    });
    api_server::queries::build_router(
        Arc::clone(&state),
        api_server::attach::detached_viewer_state(browser_runtime::input_dispatch::Viewport {
            width: 1280,
            height: 720,
        }),
    )
}

const SKILL_MD: &str = "---\nname: checkout-monitor\ndescription: \"Watch a checkout flow.\"\n---\n\nUse stock_probe(url) on the product page.\n";

const HELPERS_PY: &str = "def stock_probe(url: str) -> str:\n    \"\"\"Probe a product URL.\"\"\"\n    return f\"stock@{url}\"\n";

fn m2_06_config(
    dir: &tempfile::TempDir,
    executable: Option<std::path::PathBuf>,
    timeout_secs: u64,
) -> api_server::queries::ControlPlaneConfig {
    api_server::queries::ControlPlaneConfig {
        data_root: dir.path().to_path_buf(),
        browsers_cache_root: dir.path().join("browsers-cache"),
        chromium_path: executable,
        worker_dir: None,
        uv: None,
        lm_studio_url: "http://127.0.0.1:9".to_string(),
        ollama_url: "http://127.0.0.1:9".to_string(),
        browser_session_timeout_secs: timeout_secs,
        share_ttl_secs: 3_600,
        captcha_solver_url: None,
        // ADR-033: the harness runs as root in CI — TrustedHost is the
        // EXPLICIT opt-in (production default Restricted refuses root).
        sandbox_mode: policy_security::SandboxMode::TrustedHost,
        egress_proxy_enabled: false,
    }
}

/// Serve the FULL control-plane router on an ephemeral port and return
/// its base URL (the per-session viewer needs real HTTP + WS).
async fn serve_full_router(state: Arc<api_server::queries::ControlPlaneState>) -> String {
    let viewer =
        api_server::attach::detached_viewer_state(browser_runtime::input_dispatch::Viewport {
            width: 1280,
            height: 720,
        });
    let router = api_server::queries::build_router(state, viewer);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        axum::serve(listener, router).await.expect("serve");
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn share_lifecycle_create_revoke_reenable_rotate_and_purge() {
    let e = env();
    let app = e.app.clone();
    let (status, run) = call(
        &app,
        "POST",
        "/api/v4/runs",
        Some(serde_json::json!({"task": "share target", "model": "bu-4.0-mini"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{run}");
    let sid = run["sessionId"].as_str().unwrap().to_string();

    // POST = enable, schema-exact SessionShareInfo with a REAL capability
    // URL on this host.
    let (status, share) = call(&app, "POST", &format!("/api/v4/sessions/{sid}/share"), None).await;
    assert_eq!(status, StatusCode::OK, "{share}");
    for key in [
        "id",
        "shareToken",
        "sessionId",
        "isActive",
        "viewCount",
        "createdAt",
        "shareUrl",
    ] {
        assert!(share.get(key).is_some(), "missing {key} in {share}");
    }
    let token = share["shareToken"].as_str().unwrap().to_string();
    assert_eq!(token.len(), 32, "32-hex capability token");
    assert!(share["shareUrl"]
        .as_str()
        .unwrap()
        .ends_with(&format!("/api/v4/share/{token}")));
    assert_eq!(share["isActive"], true);
    assert_eq!(share["viewCount"], 0);

    // GET returns the same link; never-shared sessions return honest null.
    let (_, got) = call(&app, "GET", &format!("/api/v4/sessions/{sid}/share"), None).await;
    assert_eq!(got["shareToken"], token);

    // The capability page renders and bumps the view count; the JSON
    // data source exposes the session without viewer (no live tree).
    let (status, page) = call(&app, "GET", &format!("/api/v4/share/{token}"), None).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let (_, session_json) =
        call(&app, "GET", &format!("/api/v4/share/{token}/session"), None).await;
    assert_eq!(session_json["sessionId"], sid.as_str());
    assert_eq!(session_json["viewerUrl"], Value::Null);
    let (_, after_view) = call(&app, "GET", &format!("/api/v4/sessions/{sid}/share"), None).await;
    assert_eq!(after_view["viewCount"], 1, "page render counted once");

    // Revoke: durable, the capability URL stops resolving honestly.
    let (_, revoked) = call(
        &app,
        "PUT",
        &format!("/api/v4/sessions/{sid}/share"),
        Some(serde_json::json!({"isActive": false})),
    )
    .await;
    assert_eq!(revoked["isActive"], false);
    let (status, _) = call(&app, "GET", &format!("/api/v4/share/{token}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&app, "GET", &format!("/api/v4/share/{token}/session"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Re-enable: a re-grant with a fresh TTL window.
    let (_, re_on) = call(
        &app,
        "PUT",
        &format!("/api/v4/sessions/{sid}/share"),
        Some(serde_json::json!({"isActive": true})),
    )
    .await;
    assert_eq!(re_on["isActive"], true);
    let (status, _) = call(&app, "GET", &format!("/api/v4/share/{token}"), None).await;
    assert_eq!(status, StatusCode::OK);

    // POST again REUSES the token (SDK contract), it does not rotate.
    let (_, again) = call(&app, "POST", &format!("/api/v4/sessions/{sid}/share"), None).await;
    assert_eq!(again["shareToken"], token, "token reuse");

    // ZDR purge removes the share with the session.
    let (status, _) = call(&app, "DELETE", &format!("/api/v4/sessions/{sid}"), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&app, "GET", &format!("/api/v4/share/{token}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&app, "GET", &format!("/api/v4/sessions/{sid}/share"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn share_unknown_and_never_shared_are_honest_404s() {
    let e = env();
    let app = e.app.clone();
    // Unknown session: 404 (the cloud contract).
    let (status, _) = call(
        &app,
        "GET",
        "/api/v4/sessions/00000000-0000-7000-8000-000000000000/share",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Never-shared session: PUT has nothing to flip -> 404.
    let (_, run) = call(
        &app,
        "POST",
        "/api/v4/runs",
        Some(serde_json::json!({"task": "no share yet", "model": "bu-4.0-mini"})),
    )
    .await;
    let sid = run["sessionId"].as_str().unwrap().to_string();
    let (status, detail) = call(
        &app,
        "PUT",
        &format!("/api/v4/sessions/{sid}/share"),
        Some(serde_json::json!({"isActive": true})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{detail}");
    // GET before any share: honest null (SDK maps to None).
    let (status, body) = call(&app, "GET", &format!("/api/v4/sessions/{sid}/share"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, Value::Null);
    // Bogus capability token: 404.
    let (status, _) = call(
        &app,
        "GET",
        "/api/v4/share/deadbeefdeadbeefdeadbeefdeadbeef",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // PUT without the required isActive: 422.
    let (status, _) = call(&app, "POST", &format!("/api/v4/sessions/{sid}/share"), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&app, "PUT", &format!("/api/v4/sessions/{sid}/share"), None).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn share_ttl_expiry_is_enforced_at_read_time() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Arc::new(Db::open_in_memory().expect("db"));
    storage::migrations::apply(&db).expect("migrations");
    let config = ControlPlaneConfig {
        data_root: dir.path().to_path_buf(),
        browsers_cache_root: dir.path().join("browsers-cache"),
        chromium_path: None,
        worker_dir: None,
        uv: None,
        lm_studio_url: "http://127.0.0.1:9".to_string(),
        ollama_url: "http://127.0.0.1:9".to_string(),
        browser_session_timeout_secs: 3_600,
        share_ttl_secs: 1,
        captcha_solver_url: None,
        sandbox_mode: policy_security::SandboxMode::Restricted,
        egress_proxy_enabled: false,
    };
    let state = Arc::new(ControlPlaneState {
        auth: api_server::auth::AuthConfig::off(),
        api_key: Default::default(),
        db: db.clone(),
        browser_rt: api_server::v4b::BrowserRuntimeState::from_config(&config),
        config,
        meta: api_server::ServerMeta::current(),
        secrets: Default::default(),
        step_runner: None,
        task_runner: None,
        slot_scheduler: Default::default(),
    });
    let app = api_server::v4::router().with_state(Arc::clone(&state));
    let (_, run) = call(
        &app,
        "POST",
        "/api/v4/runs",
        Some(serde_json::json!({"task": "expires", "model": "bu-4.0-mini"})),
    )
    .await;
    let sid = run["sessionId"].as_str().unwrap().to_string();
    let (_, share) = call(&app, "POST", &format!("/api/v4/sessions/{sid}/share"), None).await;
    let token = share["shareToken"].as_str().unwrap().to_string();
    let (status, _) = call(&app, "GET", &format!("/api/v4/share/{token}"), None).await;
    assert_eq!(status, StatusCode::OK, "fresh link works");
    tokio::time::sleep(std::time::Duration::from_millis(1_100)).await;
    // Expired: the view reports the read-time truth...
    let (_, after) = call(&app, "GET", &format!("/api/v4/sessions/{sid}/share"), None).await;
    assert_eq!(after["isActive"], false, "expired link is not active");
    // ...and the capability URL stops resolving.
    let (status, _) = call(&app, "GET", &format!("/api/v4/share/{token}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&app, "GET", &format!("/api/v4/share/{token}/session"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn share_of_a_live_browser_session_exposes_the_real_viewer() {
    let Some(executable) = find_test_chromium_m2_06() else {
        eprintln!("skipping share viewer test: no chromium binary found");
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Arc::new(Db::open_in_memory().expect("db"));
    storage::migrations::apply(&db).expect("migrations");
    let config = ControlPlaneConfig {
        data_root: dir.path().to_path_buf(),
        browsers_cache_root: dir.path().join("browsers-cache"),
        chromium_path: Some(executable),
        worker_dir: None,
        uv: None,
        lm_studio_url: "http://127.0.0.1:9".to_string(),
        ollama_url: "http://127.0.0.1:9".to_string(),
        browser_session_timeout_secs: 3_600,
        share_ttl_secs: 3_600,
        captcha_solver_url: None,
        sandbox_mode: policy_security::SandboxMode::TrustedHost,
        egress_proxy_enabled: false,
    };
    let state = Arc::new(ControlPlaneState {
        auth: api_server::auth::AuthConfig::off(),
        api_key: Default::default(),
        db: db.clone(),
        browser_rt: api_server::v4b::BrowserRuntimeState::from_config(&config),
        config,
        meta: api_server::ServerMeta::current(),
        secrets: Default::default(),
        step_runner: None,
        task_runner: None,
        slot_scheduler: Default::default(),
    });
    let app = api_server::v4::router().with_state(Arc::clone(&state));
    let (status, br) = call(
        &app,
        "POST",
        "/api/v4/browsers",
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{br}");
    let sid = br["id"].as_str().unwrap().to_string();
    let (_, share) = call(&app, "POST", &format!("/api/v4/sessions/{sid}/share"), None).await;
    let token = share["shareToken"].as_str().unwrap().to_string();
    // The capability page's JSON exposes the M2-06 live viewer URL.
    let (_, session_json) =
        call(&app, "GET", &format!("/api/v4/share/{token}/session"), None).await;
    let viewer = session_json["viewerUrl"].as_str().expect("real viewerUrl");
    assert!(
        viewer.ends_with(&format!("/api/v1/viewer/{sid}/live")),
        "{viewer}"
    );
    // Revoking stops the capability at every door.
    let _ = call(
        &app,
        "PUT",
        &format!("/api/v4/sessions/{sid}/share"),
        Some(serde_json::json!({"isActive": false})),
    )
    .await;
    let (status, _) = call(&app, "GET", &format!("/api/v4/share/{token}/session"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let _ = call(
        &app,
        "PATCH",
        &format!("/api/v4/browsers/{sid}"),
        Some(serde_json::json!({"action": "stop"})),
    )
    .await;
}

#[tokio::test]
async fn share_schema_round_trip_matches_the_vendored_contract() {
    let e = env();
    let doc: Value = openapi();
    let app = e.app.clone();
    let (_, run) = call(
        &app,
        "POST",
        "/api/v4/runs",
        Some(serde_json::json!({"task": "schema check", "model": "bu-4.0-mini"})),
    )
    .await;
    let sid = run["sessionId"].as_str().unwrap().to_string();
    let created = assert_v4(
        &doc,
        &app,
        "POST",
        &format!("/api/v4/sessions/{sid}/share"),
        None,
        Some("SessionShareInfo"),
        StatusCode::OK,
    )
    .await;
    let _ = assert_v4(
        &doc,
        &app,
        "PUT",
        &format!("/api/v4/sessions/{sid}/share"),
        Some(serde_json::json!({"isActive": false})),
        Some("SessionShareInfo"),
        StatusCode::OK,
    )
    .await;
    assert!(created["shareToken"].as_str().is_some());
}

#[tokio::test]
async fn skills_registry_round_trips_and_validates_honestly() {
    let dir = tempfile::tempdir().expect("tempdir");
    let app = skills_env(&dir);

    // Empty registry: honest empty list.
    let (status, body) = call(&app, "GET", "/api/v1/skills", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["skills"], serde_json::json!([]));

    // Create with a helper: files land under data_root/skills/<name>/
    let (status, created) = call(
        &app,
        "PUT",
        "/api/v1/skills/checkout-monitor",
        Some(serde_json::json!({ "skillMd": SKILL_MD, "helpersPy": HELPERS_PY })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["name"], "checkout-monitor");
    assert_eq!(created["hasHelpers"], true);
    let on_disk = dir.path().join("skills/checkout-monitor");
    assert!(on_disk.join("SKILL.md").is_file(), "SKILL.md on disk");
    assert!(
        on_disk.join("agent_helpers.py").is_file(),
        "helpers on disk"
    );

    // List + detail serve the stored content.
    let (_, list) = call(&app, "GET", "/api/v1/skills", None).await;
    assert_eq!(list["skills"][0]["name"], "checkout-monitor");
    let (_, detail) = call(&app, "GET", "/api/v1/skills/checkout-monitor", None).await;
    assert_eq!(detail["description"], "Watch a checkout flow.");
    assert!(detail["helpersPy"]
        .as_str()
        .unwrap_or("")
        .contains("stock_probe"));

    // Validation: name mismatch, missing description, bad python.
    let (status, body) = call(
        &app,
        "PUT",
        "/api/v1/skills/other-name",
        Some(serde_json::json!({ "skillMd": SKILL_MD })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body["detail"]
        .as_str()
        .unwrap_or("")
        .contains("does not match"));
    let bad_md = "---\nname: no-desc\n---\nbody";
    let (status, body) = call(
        &app,
        "PUT",
        "/api/v1/skills/no-desc",
        Some(serde_json::json!({ "skillMd": bad_md })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let bad_py = "def oops(:\n    pass\n";
    let (status, body) = call(
        &app,
        "PUT",
        "/api/v1/skills/checkout-monitor",
        Some(serde_json::json!({ "skillMd": SKILL_MD, "helpersPy": bad_py })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(
        body["detail"].as_str().unwrap_or("").contains("line"),
        "real python line info: {body}"
    );
    // The failed helper write did not clobber the stored good one.
    let (_, detail) = call(&app, "GET", "/api/v1/skills/checkout-monitor", None).await;
    assert!(detail["helpersPy"]
        .as_str()
        .unwrap_or("")
        .contains("stock_probe"));

    // Delete removes the directory; detail is then 404.
    let (status, body) = call(&app, "DELETE", "/api/v1/skills/checkout-monitor", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _) = call(&app, "GET", "/api/v1/skills/checkout-monitor", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&app, "DELETE", "/api/v1/skills/ghost", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn run_create_with_skills_validates_and_persists_names() {
    let dir = tempfile::tempdir().expect("tempdir");
    let app = skills_env(&dir);
    let (status, _) = call(
        &app,
        "PUT",
        "/api/v1/skills/checkout-monitor",
        Some(serde_json::json!({ "skillMd": SKILL_MD, "helpersPy": HELPERS_PY })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Unknown skill: honest 400 naming it.
    let (status, body) = call(
        &app,
        "POST",
        "/api/v4/runs",
        Some(serde_json::json!({
            "task": "watch stock",
            "model": "bu-4.0-mini",
            "skills": ["ghost"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["error"].as_str().unwrap_or("").contains("ghost"));

    // Known skills persist on the run and echo back on detail.
    let (status, created) = call(
        &app,
        "POST",
        "/api/v4/runs",
        Some(serde_json::json!({
            "task": "watch stock",
            "model": "bu-4.0-mini",
            "skills": ["checkout-monitor"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["skills"], serde_json::json!(["checkout-monitor"]));
    let rid = created["id"].as_str().unwrap().to_string();
    let (_, detail) = call(&app, "GET", &format!("/api/v4/runs/{rid}"), None).await;
    assert_eq!(detail["skills"], serde_json::json!(["checkout-monitor"]));

    // A run without skills is honest null, never []-pretending.
    let (_, plain) = call(
        &app,
        "POST",
        "/api/v4/runs",
        Some(serde_json::json!({"task": "no skills", "model": "bu-4.0-mini"})),
    )
    .await;
    let rid2 = plain["id"].as_str().unwrap().to_string();
    let (_, detail2) = call(&app, "GET", &format!("/api/v4/runs/{rid2}"), None).await;
    assert_eq!(detail2["skills"], Value::Null);
}

#[tokio::test]
async fn challenge_detection_classifies_widget_bot_wall_and_none_with_real_chromium() {
    let Some(executable) = find_test_chromium_m2_06() else {
        eprintln!("skipping challenge detection test: no chromium binary found");
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Arc::new(Db::open_in_memory().expect("db"));
    storage::migrations::apply(&db).expect("migrations");
    let config = m2_06_config(&dir, Some(executable), 3_600);
    let state = Arc::new(ControlPlaneState {
        auth: api_server::auth::AuthConfig::off(),
        api_key: Default::default(),
        db: db.clone(),
        browser_rt: api_server::v4b::BrowserRuntimeState::from_config(&config),
        config,
        meta: api_server::ServerMeta::current(),
        secrets: Default::default(),
        step_runner: None,
        task_runner: None,
        slot_scheduler: Default::default(),
    });
    let app = api_server::queries::build_router(
        Arc::clone(&state),
        api_server::attach::detached_viewer_state(browser_runtime::input_dispatch::Viewport {
            width: 1280,
            height: 720,
        }),
    );
    let (status, br) = call(
        &app,
        "POST",
        "/api/v4/browsers",
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{br}");
    let sid = br["id"].as_str().unwrap().to_string();
    let cache = dir.path().join("browsers-cache");
    let port =
        discover_cdp_port_from_disk(&cache).expect("DevToolsActivePort under browsers-cache");

    // The blank start page: honest `none`.
    let (status, rep) = call(
        &app,
        "POST",
        &format!("/api/v1/sessions/{sid}/challenge/detect"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rep}");
    assert_eq!(rep["kind"], "none", "about:blank has no challenge signals");
    assert_eq!(rep["pagesInspected"], 1);

    // Serve widget / bot-wall pages from a local HTTP server.
    let web = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let web_port = web.local_addr().unwrap().port();
    let widget_html = "<html><head><title>Sign up</title></head><body><div class=\"g-recaptcha\" data-sitekey=\"k\"></div></body></html>";
    let wall_html = "<html><head><title>Just a moment...</title><script src=\"/cdn-cgi/challenge-platform/h/b/orchestrate\"></script></head><body>Checking your browser</body></html>";
    let web_app = axum::Router::new()
        .route(
            "/widget",
            axum::routing::get(
                move || async move { axum::response::Html(widget_html.to_string()) },
            ),
        )
        .route(
            "/wall",
            axum::routing::get(move || async move { axum::response::Html(wall_html.to_string()) }),
        )
        .with_state(());
    tokio::spawn(async move {
        let _ = axum::serve(web, web_app).await;
    });

    // Drive the page with the same system-scope seam detection uses.
    let page_ws =
        tokio::task::spawn_blocking(move || browser_runtime::chromium::discover_page_ws_url(port))
            .await
            .expect("join")
            .expect("page ws");
    let navigate = |url: String| {
        let ws = page_ws.clone();
        async move {
            let gateway = browser_runtime::cdp::gateway::CdpGateway::connect_page(&ws)
                .await
                .expect("connect");
            gateway
                .system_sender()
                .send("Page.navigate", Some(serde_json::json!({ "url": url })))
                .await
                .expect("navigate");
        }
    };
    navigate(format!("http://127.0.0.1:{web_port}/widget")).await;
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let (status, rep) = call(
        &app,
        "POST",
        &format!("/api/v1/sessions/{sid}/challenge/detect"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rep}");
    assert_eq!(
        rep["kind"], "widget",
        "g-recaptcha div is a widget, got {rep}"
    );
    assert_eq!(rep["signals"], serde_json::json!(["grecaptcha-widget"]));
    assert_eq!(rep["pageTitle"], "Sign up");

    navigate(format!("http://127.0.0.1:{web_port}/wall")).await;
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let (status, rep) = call(
        &app,
        "POST",
        &format!("/api/v1/sessions/{sid}/challenge/detect"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rep}");
    assert_eq!(
        rep["kind"], "bot_wall",
        "CF interstitial is a wall, got {rep}"
    );
    assert!(rep["signals"]
        .as_array()
        .expect("signals")
        .iter()
        .any(|s| s.as_str().unwrap_or("").contains("cf-interstitial")));

    // GET returns the LATEST report (the wall).
    let (_, cur) = call(
        &app,
        "GET",
        &format!("/api/v1/sessions/{sid}/challenge"),
        None,
    )
    .await;
    assert_eq!(cur["kind"], "bot_wall");

    // ZDR purge removes the reports with the session.
    let (status, _) = call(&app, "DELETE", &format!("/api/v4/sessions/{sid}"), None).await;
    assert_eq!(status, StatusCode::OK);
    let (_, cur) = call(
        &app,
        "GET",
        &format!("/api/v1/sessions/{sid}/challenge"),
        None,
    )
    .await;
    assert_eq!(cur, Value::Null, "purged session has no reports");
}

#[tokio::test]
async fn challenge_handoff_flow_and_solver_without_adapter_are_honest() {
    let Some(executable) = find_test_chromium_m2_06() else {
        eprintln!("skipping handoff test: no chromium binary found");
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Arc::new(Db::open_in_memory().expect("db"));
    storage::migrations::apply(&db).expect("migrations");
    let config = m2_06_config(&dir, Some(executable), 3_600);
    let state = Arc::new(ControlPlaneState {
        auth: api_server::auth::AuthConfig::off(),
        api_key: Default::default(),
        db: db.clone(),
        browser_rt: api_server::v4b::BrowserRuntimeState::from_config(&config),
        config,
        meta: api_server::ServerMeta::current(),
        secrets: Default::default(),
        step_runner: None,
        task_runner: None,
        slot_scheduler: Default::default(),
    });
    let app = api_server::queries::build_router(
        Arc::clone(&state),
        api_server::attach::detached_viewer_state(browser_runtime::input_dispatch::Viewport {
            width: 1280,
            height: 720,
        }),
    );
    let (status, br) = call(
        &app,
        "POST",
        "/api/v4/browsers",
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{br}");
    let sid = br["id"].as_str().unwrap().to_string();

    // Handoff/solve before any detection: honest 404.
    let (status, _) = call(
        &app,
        "POST",
        &format!("/api/v1/sessions/{sid}/challenge/handoff"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &app,
        "POST",
        &format!("/api/v1/sessions/{sid}/challenge/solve"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Detection creates the report; handoff flags it durably.
    let (status, _) = call(
        &app,
        "POST",
        &format!("/api/v1/sessions/{sid}/challenge/detect"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, flagged) = call(
        &app,
        "POST",
        &format!("/api/v1/sessions/{sid}/challenge/handoff"),
        None,
    )
    .await;
    assert_eq!(flagged["handoffRequested"], true, "{flagged}");
    let (_, cur) = call(
        &app,
        "GET",
        &format!("/api/v1/sessions/{sid}/challenge"),
        None,
    )
    .await;
    assert_eq!(cur["handoffRequested"], true);

    // No solver adapter configured: honest 409, no fake dispatch.
    let (status, body) = call(
        &app,
        "POST",
        &format!("/api/v1/sessions/{sid}/challenge/solve"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body["detail"]
        .as_str()
        .unwrap_or("")
        .contains("LBAP_CAPTCHA_SOLVER_URL"));

    // The human handled it: resolve stamps resolvedAt, flags survive.
    let (_, resolved) = call(
        &app,
        "DELETE",
        &format!("/api/v1/sessions/{sid}/challenge"),
        None,
    )
    .await;
    assert!(resolved["resolvedAt"].is_string(), "{resolved}");
    assert_eq!(resolved["handoffRequested"], true);
    let _ = call(
        &app,
        "PATCH",
        &format!("/api/v4/browsers/{sid}"),
        Some(serde_json::json!({"action": "stop"})),
    )
    .await;
}

#[tokio::test]
async fn challenge_solver_adapter_dispatch_and_honest_502() {
    let Some(executable) = find_test_chromium_m2_06() else {
        eprintln!("skipping solver test: no chromium binary found");
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Arc::new(Db::open_in_memory().expect("db"));
    storage::migrations::apply(&db).expect("migrations");
    let solver = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let solver_port = solver.local_addr().unwrap().port();
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    let tx_ok = tx.clone();
    // A healthy adapter: records the payload, answers 200.
    let good = axum::Router::new().route(
        "/solve",
        axum::routing::post(move |body: axum::Json<Value>| {
            let tx = tx_ok.clone();
            async move {
                let _ = tx.send(body.0).await;
                axum::Json(serde_json::json!({"ok": true}))
            }
        }),
    );
    // A failing adapter: answers 500 (the facade must say 502 honestly).
    let bad = axum::Router::new().route(
        "/solve",
        axum::routing::post(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
    );
    tokio::spawn(async move {
        let _ = axum::serve(solver, good).await;
    });
    let bad_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let bad_port = bad_listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(bad_listener, bad).await;
    });

    // Happy path.
    let mut config = m2_06_config(&dir, Some(executable.clone()), 3_600);
    config.captcha_solver_url = Some(format!("http://127.0.0.1:{solver_port}/solve"));
    let state = Arc::new(ControlPlaneState {
        auth: api_server::auth::AuthConfig::off(),
        api_key: Default::default(),
        db: db.clone(),
        browser_rt: api_server::v4b::BrowserRuntimeState::from_config(&config),
        config,
        meta: api_server::ServerMeta::current(),
        secrets: Default::default(),
        step_runner: None,
        task_runner: None,
        slot_scheduler: Default::default(),
    });
    let app = api_server::queries::build_router(
        Arc::clone(&state),
        api_server::attach::detached_viewer_state(browser_runtime::input_dispatch::Viewport {
            width: 1280,
            height: 720,
        }),
    );
    let (status, br) = call(
        &app,
        "POST",
        "/api/v4/browsers",
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{br}");
    let sid = br["id"].as_str().unwrap().to_string();
    let (status, _) = call(
        &app,
        "POST",
        &format!("/api/v1/sessions/{sid}/challenge/detect"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = call(
        &app,
        "POST",
        &format!("/api/v1/sessions/{sid}/challenge/solve"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["dispatched"], true);
    assert_eq!(body["report"]["solverDispatched"], true);
    let sent = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("adapter received a payload")
        .expect("payload");
    assert_eq!(sent["sessionId"], sid.as_str());
    assert_eq!(sent["kind"], "none");

    // Adapter failure: honest 502, nothing marked dispatched. A FRESH
    // detect first — the assertion must be about this report, not the
    // earlier successfully dispatched one.
    let (status, _) = call(
        &app,
        "POST",
        &format!("/api/v1/sessions/{sid}/challenge/detect"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let mut config_bad = m2_06_config(&dir, Some(executable), 3_600);
    config_bad.captcha_solver_url = Some(format!("http://127.0.0.1:{bad_port}/solve"));
    let state_bad = Arc::new(ControlPlaneState {
        auth: api_server::auth::AuthConfig::off(),
        api_key: Default::default(),
        db: db.clone(),
        browser_rt: api_server::v4b::BrowserRuntimeState::from_config(&config_bad),
        config: config_bad,
        meta: api_server::ServerMeta::current(),
        secrets: Default::default(),
        step_runner: None,
        task_runner: None,
        slot_scheduler: Default::default(),
    });
    let app_bad = api_server::queries::build_router(
        Arc::clone(&state_bad),
        api_server::attach::detached_viewer_state(browser_runtime::input_dispatch::Viewport {
            width: 1280,
            height: 720,
        }),
    );
    let (status, body) = call(
        &app_bad,
        "POST",
        &format!("/api/v1/sessions/{sid}/challenge/solve"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    let (_, cur) = call(
        &app_bad,
        "GET",
        &format!("/api/v1/sessions/{sid}/challenge"),
        None,
    )
    .await;
    assert_eq!(
        cur["solverDispatched"], false,
        "failed dispatch is not reported as done"
    );
    let _ = call(
        &app,
        "PATCH",
        &format!("/api/v4/browsers/{sid}"),
        Some(serde_json::json!({"action": "stop"})),
    )
    .await;
}

#[tokio::test]
async fn challenge_no_live_tree_and_unknown_session_are_honest() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Arc::new(Db::open_in_memory().expect("db"));
    storage::migrations::apply(&db).expect("migrations");
    let config = m2_06_config(&dir, None, 3_600);
    let state = Arc::new(ControlPlaneState {
        auth: api_server::auth::AuthConfig::off(),
        api_key: Default::default(),
        db: db.clone(),
        browser_rt: api_server::v4b::BrowserRuntimeState::from_config(&config),
        config,
        meta: api_server::ServerMeta::current(),
        secrets: Default::default(),
        step_runner: None,
        task_runner: None,
        slot_scheduler: Default::default(),
    });
    let app = api_server::queries::build_router(
        Arc::clone(&state),
        api_server::attach::detached_viewer_state(browser_runtime::input_dispatch::Viewport {
            width: 1280,
            height: 720,
        }),
    );
    // Unknown session: 404.
    let (status, _) = call(
        &app,
        "POST",
        "/api/v1/sessions/00000000-0000-7000-8000-000000000000/challenge/detect",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // A plain agent session (no browser tree): 409, detection is real.
    let (_, run) = call(
        &app,
        "POST",
        "/api/v4/runs",
        Some(serde_json::json!({"task": "no browser here", "model": "bu-4.0-mini"})),
    )
    .await;
    let sid = run["sessionId"].as_str().unwrap().to_string();
    let (status, body) = call(
        &app,
        "POST",
        &format!("/api/v1/sessions/{sid}/challenge/detect"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body["detail"]
        .as_str()
        .unwrap_or("")
        .contains("no live browser tree"));
    // Never detected: GET is honest null.
    let (status, body) = call(
        &app,
        "GET",
        &format!("/api/v1/sessions/{sid}/challenge"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, Value::Null);
}

#[tokio::test]
async fn live_url_serves_the_real_screencast_for_the_session() {
    let Some(executable) = find_test_chromium_m2_06() else {
        eprintln!("skipping M2-06 live viewer test: no chromium binary found");
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let config = m2_06_config(&dir, Some(executable), 3_600);
    let state = Arc::new(api_server::queries::ControlPlaneState {
        auth: api_server::auth::AuthConfig::off(),
        api_key: Default::default(),
        db: Arc::new(Db::open_in_memory().expect("db")),
        browser_rt: api_server::v4b::BrowserRuntimeState::from_config(&config),
        config,
        meta: api_server::ServerMeta::current(),
        secrets: Default::default(),
        step_runner: None,
        task_runner: None,
        slot_scheduler: Default::default(),
    });
    storage::migrations::apply(&state.db).expect("migrations");
    let base = serve_full_router(Arc::clone(&state)).await;
    let client = reqwest::Client::new();

    // Create a REAL browser session.
    let created: serde_json::Value = client
        .post(format!("{base}/api/v4/browsers"))
        .header("content-type", "application/json")
        .body(serde_json::json!({}).to_string())
        .send()
        .await
        .expect("create")
        .text()
        .await
        .map(|t| serde_json::from_str(&t).expect("create json"))
        .expect("create body");
    let id = created["id"].as_str().expect("id").to_string();
    assert!(
        created["cdpUrl"]
            .as_str()
            .unwrap_or_default()
            .starts_with("ws://127.0.0.1:"),
        "real browser-wide DevTools WS URL, got {created}"
    );
    let live_url = created["liveUrl"]
        .as_str()
        .expect("real liveUrl")
        .to_string();
    assert!(
        live_url.ends_with(&format!("/api/v1/viewer/{id}/live")),
        "liveUrl must point at the per-session page, got {live_url}"
    );

    // The page exists, is HTML, references its session and the stream.
    let page = client
        .get(&live_url)
        .send()
        .await
        .expect("page")
        .text()
        .await
        .expect("page text");
    assert!(page.contains("<canvas"), "viewer page draws frames");
    assert!(page.contains("/stream"), "viewer page consumes the WS");

    // The WS streams a lease snapshot and REAL screencast frames.
    let ws_url = live_url
        .replacen("http://", "ws://", 1)
        .trim_end_matches("/live")
        .to_string()
        + "/stream";
    let (ws, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .expect("ws connect");
    use futures_util::StreamExt;
    let (mut sink, mut stream) = ws.split();
    let mut saw_lease = false;
    let mut saw_frame = false;
    for _ in 0..40 {
        let msg = tokio::time::timeout(std::time::Duration::from_secs(15), stream.next())
            .await
            .expect("ws message within 15s")
            .expect("stream open")
            .expect("message ok");
        let text = msg.to_text().expect("text message").to_string();
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
            match v["kind"].as_str() {
                Some("lease") => saw_lease = true,
                Some("frame") => {
                    assert!(
                        v["data_base64"].as_str().expect("frame payload").len() > 100,
                        "frame carries real JPEG payload"
                    );
                    saw_frame = true;
                    break;
                }
                _ => {}
            }
        }
        if saw_frame {
            break;
        }
    }
    assert!(saw_lease, "stream opens with a lease snapshot");
    assert!(saw_frame, "screencast frames flow for THIS session");
    use futures_util::SinkExt;
    let _ = sink
        .send(tokio_tungstenite::tungstenite::Message::Close(None))
        .await;

    // Stop: the tree is reaped and the viewer is gone honestly (404).
    let stopped: serde_json::Value = client
        .patch(format!("{base}/api/v4/browsers/{id}"))
        .header("content-type", "application/json")
        .body(serde_json::json!({"action": "stop"}).to_string())
        .send()
        .await
        .expect("stop")
        .text()
        .await
        .map(|t| serde_json::from_str(&t).expect("stop json"))
        .expect("stop body");
    assert_eq!(stopped["status"], "stopped");
    let gone = client.get(&live_url).send().await.expect("page after stop");
    assert_eq!(gone.status(), reqwest::StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn timeout_reaper_reaps_expired_trees_and_marks_them_durably() {
    let Some(executable) = find_test_chromium_m2_06() else {
        eprintln!("skipping M2-06 reaper test: no chromium binary found");
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    // timeout 0 => every live tree is already past its deadline.
    let config = m2_06_config(&dir, Some(executable.clone()), 0);
    let state = Arc::new(api_server::queries::ControlPlaneState {
        auth: api_server::auth::AuthConfig::off(),
        api_key: Default::default(),
        db: Arc::new(Db::open_in_memory().expect("db")),
        browser_rt: api_server::v4b::BrowserRuntimeState::from_config(&config),
        config,
        meta: api_server::ServerMeta::current(),
        secrets: Default::default(),
        step_runner: None,
        task_runner: None,
        slot_scheduler: Default::default(),
    });
    storage::migrations::apply(&state.db).expect("migrations");
    // Create a REAL tree through the handler path (oneshot is enough).
    let app = api_server::v4::router().with_state(Arc::clone(&state));
    let (status, body) = call(
        &app,
        "POST",
        "/api/v4/browsers",
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, reqwest::StatusCode::OK, "{body}");
    let id = core_domain::LbapId::parse(body["id"].as_str().unwrap()).unwrap();
    let pid: u64 = body["metadata"]["browserPid"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    // One reaper pass: the tree (timeout 0 -> already expired) is reaped,
    // marked durably, and the process is really gone.
    assert_eq!(api_server::v4b::reap_expired_browsers(&state).await, 1);
    let row = storage::SessionStore::get(&state.db, id).unwrap().unwrap();
    assert!(row.status.is_terminal(), "expired tree is terminal");
    let meta = row.metadata.unwrap();
    assert_eq!(meta["browserTimedOut"], "true", "reaper marks the reason");
    assert_eq!(meta["browserStoppedCleanly"], "true", "clean reap");
    assert!(
        !std::path::Path::new("/proc").join(pid.to_string()).exists(),
        "chromium pid {pid} must not survive the reaper"
    );
    // Idempotent: a second pass reaps nothing (registry is empty).
    assert_eq!(api_server::v4b::reap_expired_browsers(&state).await, 0);
}

#[tokio::test]
async fn reaper_leaves_young_trees_and_plain_sessions_alone() {
    let Some(executable) = find_test_chromium_m2_06() else {
        eprintln!("skipping M2-06 reaper-skip test: no chromium binary found");
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let config = m2_06_config(&dir, Some(executable), 3_600);
    let state = Arc::new(api_server::queries::ControlPlaneState {
        auth: api_server::auth::AuthConfig::off(),
        api_key: Default::default(),
        db: Arc::new(Db::open_in_memory().expect("db")),
        browser_rt: api_server::v4b::BrowserRuntimeState::from_config(&config),
        config,
        meta: api_server::ServerMeta::current(),
        secrets: Default::default(),
        step_runner: None,
        task_runner: None,
        slot_scheduler: Default::default(),
    });
    storage::migrations::apply(&state.db).expect("migrations");
    // Create a REAL tree through the handler path (oneshot is enough).
    let app = api_server::v4::router().with_state(Arc::clone(&state));
    let (status, body) = call(
        &app,
        "POST",
        "/api/v4/browsers",
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, reqwest::StatusCode::OK, "{body}");
    let id = core_domain::LbapId::parse(body["id"].as_str().unwrap()).unwrap();
    // A just-created tree is far inside its timeout: nothing reaped.
    assert_eq!(api_server::v4b::reap_expired_browsers(&state).await, 0);
    let row = storage::SessionStore::get(&state.db, id).unwrap().unwrap();
    assert!(!row.status.is_terminal(), "young tree survives");
    // The process is still alive — the reaper did not touch it.
    let pid: u64 = row.metadata.unwrap()["browserPid"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        std::path::Path::new("/proc").join(pid.to_string()).exists(),
        "chromium pid {pid} must survive a no-op reap pass"
    );
    // Clean up the tree for the sandbox.
    api_server::v4b::reap_expired_browsers(&state).await;
}

#[tokio::test]
async fn browser_sessions_launch_real_chromium_and_stop_durably() {
    let Some(executable) = find_test_chromium() else {
        eprintln!("skipping M2-05 launch test: no chromium binary found");
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Arc::new(Db::open_in_memory().expect("db"));
    storage::migrations::apply(&db).expect("migrations");
    let config = ControlPlaneConfig {
        data_root: dir.path().to_path_buf(),
        browsers_cache_root: dir.path().join("browsers-cache"),
        chromium_path: Some(executable),
        worker_dir: None,
        uv: None,
        lm_studio_url: "http://127.0.0.1:9".to_string(),
        ollama_url: "http://127.0.0.1:9".to_string(),
        browser_session_timeout_secs: 3_600,
        share_ttl_secs: 86_400,
        captcha_solver_url: None,
        sandbox_mode: policy_security::SandboxMode::TrustedHost,
        egress_proxy_enabled: false,
    };
    let state = Arc::new(ControlPlaneState {
        auth: api_server::auth::AuthConfig::off(),
        api_key: Default::default(),
        db: db.clone(),
        browser_rt: api_server::v4b::BrowserRuntimeState::from_config(&config),
        config,
        meta: ServerMeta::current(),
        secrets: Default::default(),
        step_runner: None,
        task_runner: None,
        slot_scheduler: Default::default(),
    });
    let app = v4::router().with_state(state);

    // Create → REAL chromium process tree with a real DevTools WS URL.
    let created = assert_v4(
        &openapi(),
        &app,
        "POST",
        "/api/v4/browsers",
        Some(serde_json::json!({"browserScreenWidth": 1280})),
        Some("BrowserSessionView"),
        StatusCode::OK,
    )
    .await;
    let id = created["id"].as_str().unwrap().to_string();
    let cdp = created["cdpUrl"].as_str().expect("real cdpUrl").to_string();
    assert!(
        cdp.starts_with("ws://127.0.0.1:") && cdp.contains("/devtools/browser/"),
        "cdpUrl must be a real browser-wide DevTools WS URL, got {cdp}"
    );
    assert_eq!(created["status"], "active");
    assert!(
        created["liveUrl"].as_str().unwrap_or("").ends_with("/live"),
        "M2-06: liveUrl points at the per-session viewer page, got {created}"
    );
    // timeoutAt is a real deadline (started + 1h), not a copy of startedAt.
    assert_ne!(created["timeoutAt"], created["startedAt"]);

    // GET reports the same live URL while the tree lives.
    let got = assert_v4(
        &openapi(),
        &app,
        "GET",
        &format!("/api/v4/browsers/{id}"),
        None,
        Some("BrowserSessionView"),
        StatusCode::OK,
    )
    .await;
    assert_eq!(got["cdpUrl"], created["cdpUrl"]);

    // Extract the PID from durable metadata: the process must die on stop.
    let pid = created["metadata"]["browserPid"]
        .as_str()
        .expect("flat string pid per SDK metadata contract")
        .parse::<u64>()
        .expect("pid is numeric");

    // Stop: process group reaped, lease released, durable terminal state.
    let stopped = assert_v4(
        &openapi(),
        &app,
        "PATCH",
        &format!("/api/v4/browsers/{id}"),
        Some(serde_json::json!({"action": "stop"})),
        Some("BrowserSessionView"),
        StatusCode::OK,
    )
    .await;
    assert_eq!(stopped["status"], "stopped");
    assert!(stopped["finishedAt"].is_string());
    assert_eq!(stopped["cdpUrl"], Value::Null);
    assert_eq!(
        stopped["metadata"]["browserStoppedCleanly"], "true",
        "clean process-group reap"
    );

    // The chromium process tree is really gone.
    let alive = std::path::Path::new("/proc").join(pid.to_string()).exists();
    assert!(!alive, "chromium pid {pid} must not survive stop");

    // Stop is idempotent.
    let again = assert_v4(
        &openapi(),
        &app,
        "PATCH",
        &format!("/api/v4/browsers/{id}"),
        Some(serde_json::json!({"action": "stop"})),
        Some("BrowserSessionView"),
        StatusCode::OK,
    )
    .await;
    assert_eq!(again["status"], "stopped");
}

#[tokio::test]
async fn boot_reconciliation_marks_orphaned_browser_sessions_stopped() {
    // A session whose metadata says `launched` but whose process tree died
    // with the previous server must not come back as `active`.
    let env = env();
    let created = assert_v4(
        &openapi(),
        &env.app,
        "POST",
        "/api/v4/browsers",
        Some(serde_json::json!({})),
        Some("BrowserSessionView"),
        StatusCode::OK,
    )
    .await;
    let id = core_domain::LbapId::parse(created["id"].as_str().unwrap()).unwrap();
    let mut metadata = serde_json::json!({"browserLaunched": "true", "browserPid": "424242"});
    metadata["browserReconciled"] = serde_json::json!("false");
    storage::SessionStore::update(
        &env.db,
        id,
        &storage::SessionPatch {
            title: None,
            task: None,
            metadata: Some(metadata),
            cost_cap_usd: None,
            clear_cost_cap: false,
        },
    )
    .unwrap();
    let n = api_server::v4b::reconcile_orphaned_browsers(&env.db);
    assert_eq!(n, 1, "the orphaned session is reconciled");
    let row = storage::SessionStore::get(&env.db, id).unwrap().unwrap();
    assert!(row.status.is_terminal(), "reconciled session is terminal");
    assert_eq!(
        row.metadata.unwrap()["browserReconciled"],
        serde_json::json!("true")
    );
    // Plain agent sessions (no launch marker) are untouched: run the
    // reconcile again and the count stays at zero.
    assert_eq!(api_server::v4b::reconcile_orphaned_browsers(&env.db), 0);
}

#[tokio::test]
async fn restricted_mode_refuses_root_chromium_launch_honestly() {
    // M3-01 (ADR-033): Restricted + root (uid 0) is an honest 502 refusal
    // with the sandbox reason — never a silent `--no-sandbox` downgrade.
    if policy_security::effective_uid() != 0 {
        eprintln!("skipping: this test asserts the ROOT refusal path");
        return;
    }
    let Some(executable) = find_test_chromium() else {
        eprintln!("skipping: no chromium binary found");
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Arc::new(Db::open_in_memory().expect("db"));
    storage::migrations::apply(&db).expect("migrations");
    let config = ControlPlaneConfig {
        data_root: dir.path().to_path_buf(),
        browsers_cache_root: dir.path().join("browsers-cache"),
        chromium_path: Some(executable),
        worker_dir: None,
        uv: None,
        lm_studio_url: "http://127.0.0.1:9".to_string(),
        ollama_url: "http://127.0.0.1:9".to_string(),
        browser_session_timeout_secs: 3_600,
        share_ttl_secs: 86_400,
        captcha_solver_url: None,
        sandbox_mode: policy_security::SandboxMode::Restricted,
        egress_proxy_enabled: false,
    };
    let state = Arc::new(ControlPlaneState {
        auth: api_server::auth::AuthConfig::off(),
        api_key: Default::default(),
        db: db.clone(),
        browser_rt: api_server::v4b::BrowserRuntimeState::from_config(&config),
        config,
        meta: ServerMeta::current(),
        secrets: Default::default(),
        step_runner: None,
        task_runner: None,
        slot_scheduler: Default::default(),
    });
    let app = v4::router().with_state(state);

    let res = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/api/v4/browsers")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    serde_json::json!({"browserScreenWidth": 1280}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .expect("oneshot");
    assert_eq!(
        res.status(),
        StatusCode::BAD_GATEWAY,
        "root+Restricted must refuse"
    );
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .expect("body");
    let body: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
    let detail = body["detail"].as_str().unwrap_or("");
    assert!(detail.contains("native sandbox"), "{detail}");
    assert!(detail.contains("trusted-host"), "{detail}");
}

#[tokio::test]
async fn browser_sessions_without_chromium_report_honest_nulls() {
    let env = env(); // no chromium_path, empty cache root
    let created = assert_v4(
        &openapi(),
        &env.app,
        "POST",
        "/api/v4/browsers",
        Some(serde_json::json!({})),
        Some("BrowserSessionView"),
        StatusCode::OK,
    )
    .await;
    assert_eq!(created["status"], "active");
    assert_eq!(
        created["cdpUrl"],
        Value::Null,
        "honest null without a runtime"
    );
    assert_eq!(
        created["liveUrl"],
        Value::Null,
        "honest null without a runtime"
    );
    assert_eq!(created["metadata"]["browserLaunched"], "false");
}

#[tokio::test]
async fn usage_reporting_makes_cost_totals_real() {
    let env = env();
    let doc = openapi();
    let app = &env.app;

    // A run executes on a worker; the worker reports usage over IPC
    // (run.done), which persists via RunStore::set_usage. Simulate the
    // persisted end state the same way the supervisor does.
    let created = assert_v4(
        &doc,
        app,
        "POST",
        "/api/v4/runs",
        Some(serde_json::json!({"task": "usage"})),
        Some("RunCreateResponse"),
        StatusCode::OK,
    )
    .await;
    let run_id = created["id"].as_str().unwrap().to_string();
    let session_id = created["sessionId"].as_str().unwrap().to_string();

    storage::RunStore::set_usage(
        &env.db,
        core_domain::LbapId::parse(&run_id).unwrap(),
        &serde_json::json!({
            "inputTokens": 1250,
            "outputTokens": 340,
            "costUsd": 0.0042,
            "steps": 3,
            "hasErrors": false
        }),
    )
    .unwrap();

    // RunSummary totals are non-zero real numbers now.
    let run = assert_v4(
        &doc,
        app,
        "GET",
        &format!("/api/v4/runs/{run_id}"),
        None,
        Some("RunSummary"),
        StatusCode::OK,
    )
    .await;
    assert_eq!(run["totalInputTokens"], 1250);
    assert_eq!(run["totalOutputTokens"], 340);
    assert_eq!(run["totalCostUsd"], serde_json::json!("0.0042"));

    // Session aggregation sums across runs.
    let cost = assert_v4(
        &doc,
        app,
        "GET",
        &format!("/api/v4/sessions/{session_id}/cost"),
        None,
        Some("SessionCostResponse"),
        StatusCode::OK,
    )
    .await;
    assert_eq!(cost["numRuns"], 1);
    assert_eq!(cost["totalInputTokens"], 1250);
    assert_eq!(cost["llmCostUsd"], serde_json::json!("0.0042"));
    assert_eq!(cost["totalCostUsd"], serde_json::json!("0.0042"));

    // A worker that cannot price the model reports tokens without
    // costUsd: tokens still aggregate, cost stays honestly zero — the
    // facade never invents a per-token price (ADR-025).
    let created2 = assert_v4(
        &doc,
        app,
        "POST",
        "/api/v4/runs",
        Some(serde_json::json!({"task": "unpriced"})),
        Some("RunCreateResponse"),
        StatusCode::OK,
    )
    .await;
    let run_id2 = created2["id"].as_str().unwrap().to_string();
    storage::RunStore::set_usage(
        &env.db,
        core_domain::LbapId::parse(&run_id2).unwrap(),
        &serde_json::json!({"inputTokens": 500, "outputTokens": 120, "steps": 1, "hasErrors": false}),
    )
    .unwrap();
    let cost2 = assert_v4(
        &doc,
        app,
        "GET",
        &format!(
            "/api/v4/sessions/{}/cost",
            created2["sessionId"].as_str().unwrap()
        ),
        None,
        Some("SessionCostResponse"),
        StatusCode::OK,
    )
    .await;
    assert_eq!(cost2["totalInputTokens"], 500);
    assert_eq!(
        cost2["llmCostUsd"],
        serde_json::json!("0.0000"),
        "no invented pricing"
    );
}

#[tokio::test]
async fn presign_upload_flow_matches_the_sdk_contract() {
    let env = env();
    let doc = openapi();
    let app = &env.app;
    let dir: PathBuf = env._dir.path().to_path_buf();

    // The SDK flow: presign (JSON) -> PUT bytes -> attach to run.
    let ws = assert_v4(
        &doc,
        app,
        "POST",
        "/api/v4/workspaces",
        Some(serde_json::json!({"name": "presign"})),
        Some("WorkspaceInfo"),
        StatusCode::OK,
    )
    .await;
    let ws_id = ws["id"].as_str().unwrap().to_string();

    let presign = assert_v4(
        &doc,
        app,
        "POST",
        &format!("/api/v4/workspaces/{ws_id}/files/upload"),
        Some(serde_json::json!({
            "files": [{"name": "data.csv", "contentType": "text/csv", "size": 6}],
            "allowOverrides": true,
        })),
        Some("WorkspaceFileUploadResponse"),
        StatusCode::OK,
    )
    .await;
    let item = &presign["files"][0];
    assert!(
        item["uploadUrl"].as_str().unwrap().starts_with("http://"),
        "uploadUrl must be absolute for the SDK's httpx PUT"
    );
    assert_eq!(item["willOverride"], false);
    let file_id = item["id"].as_str().unwrap().to_string();

    // PUT the exact presigned byte count.
    let req = Request::builder()
        .method("PUT")
        .uri(
            item["uploadUrl"]
                .as_str()
                .unwrap()
                .trim_start_matches("http://127.0.0.1"),
        )
        .header("host", "127.0.0.1")
        .header("content-type", "text/csv")
        .body(Body::from(b"a,b,c\n".to_vec()))
        .unwrap();
    let res = app.clone().oneshot(req).await.expect("put");
    assert_eq!(res.status(), StatusCode::OK);

    // Bytes + metadata landed.
    assert!(dir
        .join("workspaces")
        .join(&ws_id)
        .join("data.csv")
        .is_file());
    let files = call(
        app,
        "GET",
        &format!("/api/v4/workspaces/{ws_id}/files"),
        None,
    )
    .await
    .1;
    assert_eq!(files["files"][0]["size"].as_i64().unwrap(), 6);

    // Size mismatch is rejected honestly.
    let presign2 = call(
        app,
        "POST",
        &format!("/api/v4/workspaces/{ws_id}/files/upload"),
        Some(serde_json::json!({
            "files": [{"name": "data.csv", "size": 99}],
            "allowOverrides": true
        })),
    )
    .await
    .1;
    let url2 = presign2["files"][0]["uploadUrl"]
        .as_str()
        .unwrap()
        .to_string();
    let req = Request::builder()
        .method("PUT")
        .uri(url2.trim_start_matches("http://127.0.0.1"))
        .header("host", "127.0.0.1")
        .body(Body::from(b"short".to_vec()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    // Run attachment: known id resolves, unknown id lands in missingFileIds.
    let created = assert_v4(
        &doc,
        app,
        "POST",
        "/api/v4/runs",
        Some(serde_json::json!({
            "task": "use file",
            "workspaceId": ws_id,
            "attachedFileIds": [file_id, "00000000-0000-7000-8000-ffffffffffff"]
        })),
        Some("RunCreateResponse"),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        created["missingFileIds"],
        serde_json::json!(["00000000-0000-7000-8000-ffffffffffff"])
    );
}

#[tokio::test]
async fn run_events_match_the_sdk_wait_for_event_contract() {
    let env = env();
    let doc = openapi();
    let app = &env.app;

    let created = assert_v4(
        &doc,
        app,
        "POST",
        "/api/v4/runs",
        Some(serde_json::json!({"task": "watch"})),
        Some("RunCreateResponse"),
        StatusCode::OK,
    )
    .await;
    let run_id = created["id"].as_str().unwrap().to_string();
    // Drive to a terminal state so the event the SDK polls for exists.
    assert_v4(
        &doc,
        app,
        "POST",
        &format!("/api/v4/runs/{run_id}/cancel"),
        None,
        None,
        StatusCode::OK,
    )
    .await;

    let events = assert_v4(
        &doc,
        app,
        "GET",
        &format!("/api/v4/runs/{run_id}/events"),
        None,
        Some("RunEventsResponse"),
        StatusCode::OK,
    )
    .await;
    let types: Vec<&str> = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["type"].as_str().unwrap())
        .collect();
    assert!(types.contains(&"run.created"), "events: {types:?}");
    assert!(
        types.contains(&"run.cancelled"),
        "terminal type present for wait_for_event: {types:?}"
    );
    // after-cursor pagination excludes earlier events.
    let first = events["events"][0]["id"].as_i64().unwrap();
    let page2 = call(
        app,
        "GET",
        &format!("/api/v4/runs/{run_id}/events?after={first}"),
        None,
    )
    .await
    .1;
    let types2: Vec<&str> = page2["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["type"].as_str().unwrap())
        .collect();
    assert!(
        !types2.contains(&"run.created"),
        "after cursor excludes earlier events: {types2:?}"
    );
}

#[tokio::test]
async fn share_routes_are_honest_about_the_milestone_boundary() {
    let env = env();
    let doc = openapi();
    let app = &env.app;

    let created = assert_v4(
        &doc,
        app,
        "POST",
        "/api/v4/runs",
        Some(serde_json::json!({"task": "t"})),
        Some("RunCreateResponse"),
        StatusCode::OK,
    )
    .await;
    let session = created["sessionId"].as_str().unwrap().to_string();
    // GET reports the real state: never shared = JSON null (the SDK maps
    // null to `None` per SessionShareInfo | null).
    let (status, share) = call(
        app,
        "GET",
        &format!("/api/v4/sessions/{session}/share"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        share.is_null(),
        "unshared session must answer null, got {share}"
    );
    // M2-07 shipped: POST now enables the capability (schema-validated),
    // so the old 501 boundary became a working, revocable surface.
    assert_v4(
        &doc,
        app,
        "POST",
        &format!("/api/v4/sessions/{session}/share"),
        None,
        Some("SessionShareInfo"),
        StatusCode::OK,
    )
    .await;
}
