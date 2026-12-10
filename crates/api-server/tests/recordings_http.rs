//! M10-05: the recordings wire over REAL HTTP — honest empty list, and
//! the per-session video/har routes 404 honestly when no artifacts exist.

use std::path::PathBuf;
use std::sync::Arc;

use reqwest::{Client, StatusCode};
use serde_json::Value;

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

#[tokio::test]
async fn recordings_wire_contract() {
    let s = spawn().await;

    // No recordings yet → honest empty list.
    let res = s
        .client
        .get(format!("{}/api/v4/recordings", s.base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["totalItems"].as_u64().unwrap(), 0);
    assert_eq!(body["items"].as_array().unwrap().len(), 0);

    // Unknown session → the byte routes 404 honestly (no fake mp4/har).
    for path in ["/video", "/har", "/har-summary"] {
        let res = s
            .client
            .get(format!(
                "{}/api/v4/recordings/sess-does-not-exist{path}",
                s.base
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "{path}");
    }

    // A REAL artifact (written through the same store the recorder uses)
    // shows up in the list and downloads through the byte route.
    let store =
        storage::artifacts::ArtifactStore::new(s._dir.path().join("storage")).expect("store");
    store
        .write_artifact("session-s1", "recording.mp4", b"not-a-real-mp4-but-bytes")
        .expect("write");
    store
        .write_artifact("session-s1", "network.har", b"{\"log\":{\"entries\":[]}}")
        .expect("write");
    let res = s
        .client
        .get(format!("{}/api/v4/recordings", s.base))
        .send()
        .await
        .unwrap();
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["totalItems"].as_u64().unwrap(), 1);
    assert_eq!(body["items"][0]["sessionId"], "s1");
    assert_eq!(body["items"][0]["recording"]["ext"], "mp4");
    assert_eq!(body["items"][0]["hasHar"], true);

    let res = s
        .client
        .get(format!("{}/api/v4/recordings/s1/video", s.base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()["content-type"], "video/mp4");
    let bytes = res.bytes().await.unwrap();
    assert_eq!(bytes.as_ref(), b"not-a-real-mp4-but-bytes");

    let res = s
        .client
        .get(format!("{}/api/v4/recordings/s1/har-summary", s.base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let summary: Value = res.json().await.unwrap();
    assert_eq!(summary["entryCount"].as_u64().unwrap(), 0);
    assert!(
        summary["redaction"].as_str().unwrap().contains("no URLs"),
        "{}",
        summary["redaction"]
    );
}
