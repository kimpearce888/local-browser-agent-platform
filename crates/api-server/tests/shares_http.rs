//! M9-03: the share capability (M2-07) over REAL HTTP — same harness as
//! iam_http.rs. Sessions are recorded by the runtime hub (no public HTTP
//! creation route), so the harness seeds a REAL session row through the
//! same SessionStore the server uses, then exercises the share surface
//! end-to-end: GET null → POST enable (token reuse) → PUT revoke → the
//! row stays discoverable-but-inactive; PUT on a never-created share 404s.

use std::path::PathBuf;
use std::sync::Arc;

use reqwest::{Client, StatusCode};
use serde_json::{json, Value};

use core_domain::LbapId;
use storage::{Db, SessionStore};

struct Server {
    base: String,
    client: Client,
    session_id: LbapId,
    _dir: tempfile::TempDir,
}

async fn spawn() -> Server {
    let dir = tempfile::tempdir().unwrap();
    let data_root: PathBuf = dir.path().to_path_buf();
    let db = Arc::new(Db::open(&data_root.join("control_plane.sqlite")).unwrap());
    storage::migrations::apply(&db).unwrap();

    // Seed ONE real session row through the real store (the hub's seam).
    let session = SessionStore::create(&db, LbapId::generate()).unwrap();

    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], 0));
    let bound = api_server::spawn_serve_with(addr, data_root, false)
        .await
        .unwrap();
    Server {
        base: format!("http://{bound}"),
        client: Client::new(),
        session_id: session.id,
        _dir: dir,
    }
}

fn share_path(s: &Server) -> String {
    format!("{}/api/v4/sessions/{}/share", s.base, s.session_id)
}

#[tokio::test]
async fn share_capability_lifecycle() {
    let s = spawn().await;

    // Unknown session → honest 404 (session not found).
    let res = s
        .client
        .get(format!(
            "{}/api/v4/sessions/{}/share",
            s.base,
            LbapId::generate()
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);

    // Never shared → the v4 contract answers JSON null, not 404.
    let res = s.client.get(share_path(&s)).send().await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value = res.json().await.unwrap();
    assert!(body.is_null(), "never-shared must be null, got {body}");

    // POST = enable; shareUrl echoes the request Host.
    let res = s.client.post(share_path(&s)).send().await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let enabled: Value = res.json().await.unwrap();
    assert!(enabled["isActive"].as_bool().unwrap());
    assert_eq!(enabled["viewCount"].as_u64().unwrap(), 0);
    let share_url = enabled["shareUrl"].as_str().unwrap().to_string();
    let token = enabled["shareToken"].as_str().unwrap().to_string();
    assert!(
        share_url.contains(&format!("/api/v4/share/{token}")),
        "shareUrl must carry the token: {share_url}"
    );

    // POST again → the token is REUSED (durable upsert), not rotated.
    let res = s.client.post(share_path(&s)).send().await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let re_enabled: Value = res.json().await.unwrap();
    assert_eq!(re_enabled["shareToken"].as_str().unwrap(), token);

    // PUT isActive=false = durable revoke; the row stays discoverable.
    let res = s
        .client
        .put(share_path(&s))
        .json(&json!({ "isActive": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let revoked: Value = res.json().await.unwrap();
    assert!(!revoked["isActive"].as_bool().unwrap());

    let res = s.client.get(share_path(&s)).send().await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let after: Value = res.json().await.unwrap();
    assert!(!after["isActive"].as_bool().unwrap());
    assert_eq!(after["shareToken"].as_str().unwrap(), token);

    // PUT with a missing isActive → 422 (the wire contract requires it).
    let res = s
        .client
        .put(share_path(&s))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn revoke_on_a_never_shared_session_404s() {
    let s = spawn().await;
    let res = s
        .client
        .put(share_path(&s))
        .json(&json!({ "isActive": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        StatusCode::NOT_FOUND,
        "honest 404: no share to revoke"
    );
}
