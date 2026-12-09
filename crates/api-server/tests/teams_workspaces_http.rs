//! M9-02: Teams + Workspaces LIST surfaces — REAL HTTP end-to-end over
//! the actual control-plane router (`spawn_serve_with`), same harness as
//! iam_http.rs. The list endpoints exist so the Teams/Workspaces UI
//! pages can discover ids: create → list round-trips, and archived
//! workspaces stay discoverable (deletion is the only exit).

use std::path::PathBuf;
use std::sync::Arc;

use reqwest::{Client, StatusCode};
use serde_json::{json, Value};

use storage::Db;

struct Server {
    base: String,
    client: Client,
    _dir: tempfile::TempDir,
}

async fn spawn() -> Server {
    let dir = tempfile::tempdir().unwrap();
    let data_root: PathBuf = dir.path().to_path_buf();
    let db = Arc::new(Db::open(&data_root.join("control_plane.sqlite")).unwrap());
    storage::migrations::apply(&db).unwrap();

    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], 0));
    let bound = api_server::spawn_serve_with(addr, data_root, false)
        .await
        .unwrap();
    Server {
        base: format!("http://{bound}"),
        client: Client::new(),
        _dir: dir,
    }
}

fn acme_spec() -> Value {
    json!({
        "name": "acme-scout",
        "agents": [
            {"name": "scout", "role": "research", "provider": "lm_studio", "model": "qwen3-8b"},
            {"name": "writer", "role": "author", "provider": "lm_studio", "model": "qwen3-32b"}
        ],
        "tasks": [
            {"id": "scrape", "agent": "scout", "produces": ["raw-leads"]},
            {"id": "draft", "agent": "writer", "depends_on": ["scrape"], "consumes": ["raw-leads"]}
        ],
    })
}

#[tokio::test]
async fn teams_list_roundtrip() {
    let s = spawn().await;

    // Empty store → honest empty list, not 404.
    let res = s
        .client
        .get(format!("{}/api/v4/teams", s.base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let empty: Value = res.json().await.unwrap();
    assert_eq!(empty["items"].as_array().unwrap().len(), 0);
    assert_eq!(empty["totalItems"].as_u64().unwrap(), 0);

    // Create through the real POST, then discover it through the list.
    let res = s
        .client
        .post(format!("{}/api/v4/teams", s.base))
        .json(&json!({ "spec": acme_spec() }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK, "valid spec must create");
    let created: Value = res.json().await.unwrap();
    let team_id = created["teamId"].as_str().unwrap().to_string();

    let res = s
        .client
        .get(format!("{}/api/v4/teams", s.base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let list: Value = res.json().await.unwrap();
    let items = list["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(list["totalItems"].as_u64().unwrap(), 1);
    assert_eq!(items[0]["id"].as_str().unwrap(), team_id);
    assert_eq!(items[0]["name"].as_str().unwrap(), "acme-scout");
    assert!(items[0]["createdAt"].as_str().is_some());
}

#[tokio::test]
async fn workspaces_list_roundtrip_and_archived_visibility() {
    let s = spawn().await;

    let res = s
        .client
        .get(format!("{}/api/v4/workspaces", s.base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let empty: Value = res.json().await.unwrap();
    assert_eq!(empty["totalItems"].as_u64().unwrap(), 0);

    // Body is optional on create (v4 pre-run staging) — exercise BOTH.
    let res = s
        .client
        .post(format!("{}/api/v4/workspaces", s.base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK, "unnamed workspace create");
    let res = s
        .client
        .post(format!("{}/api/v4/workspaces", s.base))
        .json(&json!({ "name": "named-ws" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let named: Value = res.json().await.unwrap();
    let ws_id = named["id"].as_str().unwrap().to_string();

    // Archive it — the list keeps it discoverable with archived=true.
    let res = s
        .client
        .patch(format!("{}/api/v4/workspaces/{ws_id}", s.base))
        .json(&json!({ "archived": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    let res = s
        .client
        .get(format!("{}/api/v4/workspaces", s.base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let list: Value = res.json().await.unwrap();
    let items = list["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "archived rows stay discoverable");
    let named_row = items
        .iter()
        .find(|r| r["id"].as_str() == Some(ws_id.as_str()))
        .expect("named workspace in list");
    assert_eq!(named_row["name"].as_str().unwrap(), "named-ws");
    assert!(named_row["archived"].as_bool().unwrap());
}
