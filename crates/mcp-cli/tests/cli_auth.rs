//! M13-01 (D4/D17/D18): the CLI/MCP client surface against a REAL
//! control-plane server with the auth gate ON.
//!
//! D4 proof: a headerless client 401'd on every /api/v4 call once
//! `LBAP_API_KEY` was active; the resolved-key client returns 200.
//! D17 proof: `sessions cost-cap` PATCHes the registered route (the old
//! POST answered 405 Method Not Allowed).
//! D18 proof: `integrations get` reads the status endpoint (the old GET
//! hit the DELETE-only disconnect route and answered 405).
//!
//! All CLI work runs inside `spawn_blocking` — the CLI client is
//! reqwest-blocking and must never be created or dropped on an async
//! runtime thread (same contract as `mcp.rs` dispatch).

use std::net::SocketAddr;

use mcp_cli::{
    execute, resolve_api_key, ApiClient, BrowsersCmd, Command, IntegrationsCmd, RunsCmd,
    SessionsCmd,
};
use serde_json::json;

async fn spawn_keyed_server() -> (SocketAddr, String, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tmpdir");
    let bound = api_server::spawn_serve_with(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        dir.path().to_path_buf(),
    )
    .await
    .expect("spawn control plane");
    // Mint + persist the local key (this turns the gate ON — exactly the
    // production path GET /api/v1/local-api-key takes).
    let url = format!("http://{bound}/api/v1/local-api-key");
    let body: serde_json::Value = reqwest::get(&url)
        .await
        .expect("mint key")
        .json()
        .await
        .expect("mint key body");
    let key = body["key"].as_str().expect("key field").to_string();
    assert!(key.starts_with("buse_"), "minted key shape: {key}");
    (bound, key, dir)
}

#[tokio::test]
async fn keyed_server_rejects_headerless_client_and_accepts_resolved_key() {
    let (bound, key, _dir) = spawn_keyed_server().await;
    let base = format!("http://{bound}");

    // The OLD behavior: no key → 401 on /api/v4 (documents the exact
    // failing path D4 closes).
    let base_for_bare = base.clone();
    let err = tokio::task::spawn_blocking(move || {
        let bare = ApiClient::new(&base_for_bare);
        bare.request("GET", "/api/v4/runs", None)
            .expect_err("headerless client must 401 against a keyed server")
    })
    .await
    .expect("join");
    assert_eq!(err.to_json()["status"], 401, "headerless must be rejected");

    // The NEW behavior: explicit key → verbatim body (the CLI envelope
    // prints the server JSON as-is).
    let doc = tokio::task::spawn_blocking(move || {
        let keyed = ApiClient::with_api_key(&base, Some(key));
        execute(
            &keyed,
            &Command::Runs {
                cmd: RunsCmd::List {
                    cursor: None,
                    limit: None,
                },
            },
        )
        .expect("keyed runs list must succeed")
    })
    .await
    .expect("join");
    assert!(doc["runs"].is_array(), "runs list body: {doc}");
}

#[tokio::test]
async fn loopback_local_key_resolution_mints_and_authenticates() {
    let (bound, _key, _dir) = spawn_keyed_server().await;
    let base = format!("http://{bound}");
    // No override, no env (the test process never sets LBAP_API_KEY) —
    // the resolver must fetch the persisted key over loopback itself.
    let (doc, resolved) = tokio::task::spawn_blocking(move || {
        let resolved = resolve_api_key(&base, None).expect("loopback resolution");
        assert!(resolved.starts_with("buse_"), "resolved key shape");
        let client = ApiClient::with_api_key(&base, Some(resolved.clone()));
        let doc = execute(
            &client,
            &Command::Runs {
                cmd: RunsCmd::List {
                    cursor: None,
                    limit: None,
                },
            },
        )
        .expect("resolved-key client must authenticate");
        (doc, resolved)
    })
    .await
    .expect("join");
    assert!(resolved.starts_with("buse_"));
    assert!(doc["runs"].is_array());
}

#[tokio::test]
async fn sessions_cost_cap_patches_the_registered_route() {
    let (bound, key, _dir) = spawn_keyed_server().await;
    let base = format!("http://{bound}");

    let (session_id, doc, cost) = tokio::task::spawn_blocking(move || {
        let client = ApiClient::with_api_key(&base, Some(key));

        // A real durable session: the browsers create returns one.
        let created = execute(
            &client,
            &Command::Browsers {
                cmd: BrowsersCmd::Create {
                    json: Some(json!({"task": "cost-cap proof"}).to_string()),
                },
            },
        )
        .expect("create browser session");
        let session_id = created["id"].as_str().expect("session id").to_string();

        // D17: PATCH (was POST → 405).
        let doc = execute(
            &client,
            &Command::Sessions {
                cmd: SessionsCmd::CostCap {
                    id: session_id.clone(),
                    json: json!({"maxCostUsd": 1.5}).to_string(),
                },
            },
        )
        .expect("cost-cap PATCH must succeed (was 405)");

        // The cost summary route still answers for the same session.
        let cost = execute(
            &client,
            &Command::Sessions {
                cmd: SessionsCmd::Cost {
                    id: session_id.clone(),
                },
            },
        )
        .expect("cost summary read-back");
        (session_id, doc, cost)
    })
    .await
    .expect("join");

    assert_eq!(
        doc["sessionId"],
        session_id.as_str(),
        "cost-cap body: {doc}"
    );
    assert!(doc["maxCostUsd"].is_string(), "usd-formatted cap: {doc}");
    assert!(cost.get("totalCostUsd").is_some(), "cost body: {cost}");
}

#[tokio::test]
async fn integrations_get_reads_the_status_endpoint() {
    let (bound, key, _dir) = spawn_keyed_server().await;
    let base = format!("http://{bound}");

    let doc = tokio::task::spawn_blocking(move || {
        let client = ApiClient::with_api_key(&base, Some(key));
        let catalog = execute(
            &client,
            &Command::Integrations {
                cmd: IntegrationsCmd::List,
            },
        )
        .expect("integrations list");
        let provider = catalog["integrations"][0]["provider"]
            .as_str()
            .expect("catalog provider id")
            .to_string();

        // D18: GET via the status endpoint (was the DELETE-only route → 405).
        execute(
            &client,
            &Command::Integrations {
                cmd: IntegrationsCmd::Get { provider },
            },
        )
        .expect("integrations get must succeed (was 405)")
    })
    .await
    .expect("join");

    assert_eq!(doc["status"], "disconnected", "status body: {doc}");
    assert_eq!(doc["isConnected"], false);
}
