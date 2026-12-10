//! M9-05: the workflows COLLECTION list over REAL HTTP — same harness as
//! teams_workspaces_http.rs. The M3-07 surface already had create,
//! per-workflow version listing, execute/resume and the executions
//! ledger; the ONE missing piece was GET /api/v4/workflows (the {id}
//! route lists VERSIONS of one workflow, not the collection). The test
//! also pins the non-breaking invariant: the version route still works
//! unchanged after the list route lands on the same collection path.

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

fn def(name: &str, url: &str) -> Value {
    json!({
        "definition": {
            "name": name,
            "steps": [{"id": "s1", "kind": "navigate", "payload": {"url": url}}],
        }
    })
}

async fn create(s: &Server, name: &str, url: &str) -> Value {
    let res = s
        .client
        .post(format!("{}/api/v4/workflows", s.base))
        .json(&def(name, url))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    res.json().await.unwrap()
}

#[tokio::test]
async fn workflow_list_contract() {
    let s = spawn().await;

    // Empty store → honest empty list (M9-02 shape).
    let res = s
        .client
        .get(format!("{}/api/v4/workflows", s.base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["totalItems"].as_u64().unwrap(), 0);
    assert_eq!(body["items"].as_array().unwrap().len(), 0);

    // Create → list round-trip carries the row fields (NOT the definition).
    let created: Value = create(&s, "alpha", "https://a.example/").await;
    let wf_a = created["workflowId"].as_str().unwrap().to_string();
    let res = s
        .client
        .get(format!("{}/api/v4/workflows", s.base))
        .send()
        .await
        .unwrap();
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["totalItems"].as_u64().unwrap(), 1);
    let item = &body["items"][0];
    assert_eq!(item["id"].as_str().unwrap(), wf_a);
    assert_eq!(item["name"].as_str().unwrap(), "alpha");
    assert_eq!(item["version"].as_u64().unwrap(), 1);
    assert!(
        item.get("definition").is_none(),
        "definitions stay on the version endpoints"
    );
    assert!(item["createdAt"].as_str().is_some());

    // Second workflow → creation order, totalItems 2.
    let created_b: Value = create(&s, "beta", "https://b.example/").await;
    let res = s
        .client
        .get(format!("{}/api/v4/workflows", s.base))
        .send()
        .await
        .unwrap();
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["totalItems"].as_u64().unwrap(), 2);
    let items = body["items"].as_array().unwrap();
    assert_eq!(items[0]["id"].as_str().unwrap(), wf_a);
    assert_eq!(
        items[1]["id"].as_str().unwrap(),
        created_b["workflowId"].as_str().unwrap()
    );

    // NON-BREAKING pin: the per-workflow VERSION route is unchanged.
    let res = s
        .client
        .get(format!("{}/api/v4/workflows/{wf_a}", s.base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let versions: Value = res.json().await.unwrap();
    assert!(
        versions.to_string().contains("definition"),
        "the versions route still returns version rows with definitions"
    );
}
