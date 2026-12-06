//! M2-08a (ADR-031) integration tests: the `lbap` CLI library against a
//! REAL api-server (`spawn_serve` on 127.0.0.1:0, tempdir data root) over
//! real HTTP. Every command group is exercised on the verified route
//! inventory, plus the four failure modes and their stable exit codes.
//!
//! JSON-document assertions go through `mcp_cli::execute` — the exact
//! dispatch path the binary prints from; exit codes additionally through
//! `mcp_cli::run`.

use clap::Parser as _;
use std::sync::OnceLock;

static SERVER: OnceLock<String> = OnceLock::new();

/// One shared real server for the whole test binary. The tempdir and the
/// runtime are leaked on purpose — the server must outlive every test.
fn base() -> String {
    SERVER
        .get_or_init(|| {
            let dir = tempfile::tempdir().expect("tempdir");
            let root = dir.path().to_path_buf();
            std::mem::forget(dir); // server reads it for the whole process lifetime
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
                // Park forever, keeping the runtime (and server task) alive.
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(3600));
                }
            });
            let bound = rx.recv().expect("server addr");
            format!("http://{bound}")
        })
        .clone()
}

fn cli_args(args: &[&str]) -> Vec<String> {
    let mut v = vec!["--base-url".to_string(), base()];
    v.extend(args.iter().map(|s| s.to_string()));
    v
}

/// Run the CLI through the library dispatch: (exit code, JSON document).
fn exec_json(args: &[&str]) -> (i32, Option<serde_json::Value>) {
    let parsed =
        mcp_cli::Cli::try_parse_from(std::iter::once("lbap".to_string()).chain(cli_args(args)));
    let cli = match parsed {
        Ok(c) => c,
        Err(_) => return (1, None),
    };
    let client = mcp_cli::ApiClient::new(&cli.base_url);
    match mcp_cli::execute(&client, &cli.command) {
        Ok(doc) => (0, Some(doc)),
        Err(e) => (e.exit_code() as i32, Some(e.to_json())),
    }
}

// ---- local commands ---------------------------------------------------------

#[test]
fn version_and_status_are_local_and_ok() {
    let (code, doc) = exec_json(&["version"]);
    assert_eq!(code, 0);
    let doc = doc.expect("json");
    assert_eq!(doc["name"], "lbap");
    assert_eq!(doc["mcp_eras"][0], "2026-07-28");
    assert_eq!(doc["mcp_eras"][1], "2025-11-25");

    let (code, doc) = exec_json(&["status"]);
    assert_eq!(code, 0);
    // Status reads the CWD's .agent/state — inside the repo it counts real boxes.
    assert!(doc.expect("json")["status"].is_string());
}

// ---- transport / usage / API error exit codes -------------------------------

#[test]
fn transport_failure_is_exit_two() {
    let code = mcp_cli::run(vec![
        "--base-url".into(),
        "http://127.0.0.1:9".into(), // discard port: nothing listens
        "runs".into(),
        "list".into(),
    ]);
    assert_eq!(code, 2);
}

#[test]
fn usage_error_is_exit_one() {
    // Bad --json payload.
    let (code, _) = exec_json(&["api", "GET", "/api/v4/runs", "--json", "{not json"]);
    assert_eq!(code, 1);
    // Unreadable file.
    let (code, _) = exec_json(&["skills", "put", "x", "--skill-md", "/nonexistent/SKILL.md"]);
    assert_eq!(code, 1);
    // Unknown command (clap parse failure).
    let code = mcp_cli::run(cli_args(&["no-such-command"]));
    assert_eq!(code, 1);
}

#[test]
fn api_error_is_exit_three_with_verbatim_body() {
    let (code, doc) = exec_json(&["runs", "get", "not-a-lbap-id"]);
    assert_eq!(code, 3);
    let doc = doc.expect("json");
    assert_eq!(doc["ok"], false);
    assert_eq!(doc["exit"], 3);
    assert!(doc["status"].is_u64());
    assert!(
        doc["error"].is_object(),
        "API error body carried verbatim: {doc}"
    );
}

// ---- runs + share flow (real durable rows) ----------------------------------

fn create_run(extra: &[&str]) -> serde_json::Value {
    let mut args = vec!["runs", "create", "--task", "cli acceptance task"];
    args.extend_from_slice(extra);
    let (code, doc) = exec_json(&args);
    assert_eq!(code, 0, "runs create failed: {doc:?}");
    doc.expect("json")
}

#[test]
fn runs_create_get_status_events_list_cancel_round_trip() {
    let created = create_run(&["--model", "bu-4.0-mini", "--idempotency-key", "cli-key-1"]);
    assert!(created["status"].is_string(), "{created}");
    let run_id = created["id"].as_str().expect("run id").to_string();
    let session_id = created["sessionId"]
        .as_str()
        .expect("session id")
        .to_string();
    assert_eq!(created["skills"], serde_json::json!([]));

    let (code, doc) = exec_json(&["runs", "get", &run_id]);
    assert_eq!(code, 0);
    assert_eq!(doc.unwrap()["id"], run_id.as_str());

    let (code, doc) = exec_json(&["runs", "status", &run_id]);
    assert_eq!(code, 0);
    assert!(doc.unwrap()["status"].is_string());

    let (code, doc) = exec_json(&["runs", "events", &run_id]);
    assert_eq!(code, 0);
    assert!(doc.unwrap().is_object(), "events envelope");

    let (code, doc) = exec_json(&["runs", "attachments", &run_id]);
    assert_eq!(code, 0);
    assert!(doc.unwrap().is_object());

    let (code, doc) = exec_json(&["runs", "list", "--limit", "10"]);
    assert_eq!(code, 0);
    assert!(doc.unwrap()["runs"].is_array());

    // Idempotent create returns the same run.
    let again = create_run(&["--idempotency-key", "cli-key-1"]);
    assert_eq!(again["id"], created["id"]);

    // Cancel the run (v4 cancel returns the full RunSummary).
    let (code, doc) = exec_json(&["runs", "cancel", &run_id]);
    assert_eq!(code, 0, "{doc:?}");
    let summary = doc.expect("summary");
    assert_eq!(summary["id"], run_id.as_str());

    // Share flow on the run's session (create -> url shape -> revoke).
    let (code, doc) = exec_json(&["sessions", "share-create", &session_id]);
    assert_eq!(code, 0, "{doc:?}");
    let share = doc.expect("share");
    assert!(
        share["shareUrl"]
            .as_str()
            .unwrap_or("")
            .contains("/api/v4/share/"),
        "{share}"
    );
    let (code, doc) = exec_json(&["sessions", "share-set", &session_id, "--active", "false"]);
    assert_eq!(code, 0, "{doc:?}");
    assert_eq!(doc.expect("share set")["isActive"], false);
}

#[test]
fn runs_create_with_unknown_skill_is_exit_three_naming_it() {
    let (code, doc) = exec_json(&["runs", "create", "--task", "t", "--skills", "ghost-skill"]);
    assert_eq!(code, 3);
    let doc = doc.expect("json");
    assert!(
        doc["error"]["error"]
            .as_str()
            .unwrap_or("")
            .contains("ghost-skill"),
        "{doc}"
    );
}

// ---- skills registry (files on disk under the server's data root) ------------

#[test]
fn skills_put_get_list_delete_round_trip_through_the_cli() {
    let dir = tempfile::tempdir().expect("skill tempdir");
    let skill_md = dir.path().join("SKILL.md");
    let helpers = dir.path().join("agent_helpers.py");
    std::fs::write(
        &skill_md,
        "---\nname: cli-skill\ndescription: \"Driven entirely through the CLI.\"\n---\n\nBody instructions.\n",
    )
    .unwrap();
    std::fs::write(
        &helpers,
        "def probe() -> str:\n    \"\"\"Probe something.\"\"\"\n    return \"ok\"\n",
    )
    .unwrap();
    let md_path = skill_md.display().to_string();
    let py_path = helpers.display().to_string();

    let (code, doc) = exec_json(&[
        "skills",
        "put",
        "cli-skill",
        "--skill-md",
        &md_path,
        "--helpers",
        &py_path,
    ]);
    assert_eq!(code, 0, "{doc:?}");
    assert_eq!(doc.expect("put")["hasHelpers"], true);

    let (code, doc) = exec_json(&["skills", "list"]);
    assert_eq!(code, 0);
    let names: Vec<String> = doc.unwrap()["skills"]
        .as_array()
        .expect("skills array")
        .iter()
        .filter_map(|s| s["name"].as_str().map(String::from))
        .collect();
    assert!(names.contains(&"cli-skill".to_string()), "{names:?}");

    let (code, doc) = exec_json(&["skills", "get", "cli-skill"]);
    assert_eq!(code, 0);
    let detail = doc.expect("detail");
    assert!(detail["skillMd"]
        .as_str()
        .unwrap_or("")
        .contains("cli-skill"));
    assert!(detail["helpersPy"].as_str().unwrap_or("").contains("probe"));

    let (code, _doc) = exec_json(&["skills", "delete", "cli-skill"]);
    assert_eq!(code, 0);
    let (code, _) = exec_json(&["skills", "get", "cli-skill"]);
    assert_eq!(code, 3, "deleted skill is an API 404 -> exit 3");

    // Bad python is rejected before storage (exit 3, real line info).
    std::fs::write(&helpers, "def oops(:\n").unwrap();
    let (code, doc) = exec_json(&[
        "skills",
        "put",
        "cli-skill",
        "--skill-md",
        &md_path,
        "--helpers",
        &py_path,
    ]);
    assert_eq!(code, 3);
    let bad = doc.expect("bad py");
    assert!(
        bad["error"]["detail"]
            .as_str()
            .unwrap_or("")
            .contains("line"),
        "{bad}"
    );
}

// ---- workspaces + read-model groups -----------------------------------------

#[test]
fn workspaces_create_get_size_files_round_trip() {
    let (code, doc) = exec_json(&["workspaces", "create", "--name", "cli-ws"]);
    assert_eq!(code, 0, "{doc:?}");
    let ws = doc.expect("workspace");
    let ws_id = ws["id"].as_str().expect("workspace id").to_string();

    let (code, doc) = exec_json(&["workspaces", "get", &ws_id]);
    assert_eq!(code, 0);
    assert_eq!(doc.unwrap()["id"], ws_id.as_str());

    let (code, doc) = exec_json(&["workspaces", "size", &ws_id]);
    assert_eq!(code, 0, "{doc:?}");
    assert!(doc.unwrap().is_object());

    let (code, doc) = exec_json(&["workspaces", "files", &ws_id]);
    assert_eq!(code, 0, "{doc:?}");
    assert!(doc.unwrap().is_object());
}

#[test]
fn read_only_groups_return_ok_documents() {
    for args in [
        vec!["sessions", "list"],
        vec!["browsers", "list"],
        vec!["profiles", "list"],
        vec!["extensions", "list"],
        vec!["policies", "list"],
        vec!["integrations", "list"],
        vec!["integrations", "categories"],
        vec!["info", "diagnostics"],
        vec!["info", "models"],
        vec!["info", "agents"],
        vec!["stripe-link"],
    ] {
        let (code, doc) = exec_json(&args);
        assert_eq!(code, 0, "group {:?} failed: {doc:?}", args);
        assert!(doc.is_some(), "group {:?} returned no JSON", args);
    }
}

// ---- challenge group maps honest errors --------------------------------------

#[test]
fn challenges_on_unknown_session_are_honest() {
    // GET is honest-null even without a durable report (ADR-029);
    // everything else 404s on an unknown session -> exit 3.
    let (code, doc) = exec_json(&["challenges", "get", "00000000-0000-7000-8000-00000000beef"]);
    assert_eq!(code, 0, "{doc:?}");
    for sub in ["detect", "handoff", "resolve", "solve"] {
        let (code, doc) = exec_json(&["challenges", sub, "00000000-0000-7000-8000-00000000beef"]);
        assert_eq!(code, 3, "challenge {sub}: {doc:?}");
    }
}

// ---- api passthrough -----------------------------------------------------------

#[test]
fn api_passthrough_reaches_the_real_server() {
    let (code, doc) = exec_json(&["api", "GET", "/api/v1/diagnostics"]);
    assert_eq!(code, 0);
    assert!(doc.is_some());
    let created = create_run(&[]);
    let run_id = created["id"].as_str().expect("run id").to_string();
    let (code, doc) = exec_json(&["api", "GET", &format!("/api/v4/runs/{run_id}")]);
    assert_eq!(code, 0);
    assert_eq!(doc.expect("get")["id"], run_id.as_str());
}
