//! M10-05: the recordings wire — session MP4 recordings + the redacted
//! HAR 1.2 summary for the `#/recordings` UI view. Artifacts live at
//! `data_root/storage/artifacts/session-{id}/recording.{mp4|webm}` +
//! `network.har` (the ADR-059 recorder + ADR-056 collector layout).
//! The list is metadata-only; the HAR download serves the collector's
//! output verbatim; the SUMMARY is deliberately host-only redaction
//! (no URLs, no headers, no bodies — the approvals/secrets precedent).

use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::{Path as AxumPath, State};
use axum::response::IntoResponse;
use serde_json::{json, Value};

use crate::queries::ControlPlaneState;
use crate::v4::{not_found, ok, ApiResult};

fn store_of(
    state: &ControlPlaneState,
) -> Result<storage::artifacts::ArtifactStore, storage::artifacts::ArtifactError> {
    storage::artifacts::ArtifactStore::new(state.config.data_root.join("storage"))
}

fn artifacts_root(state: &ControlPlaneState) -> PathBuf {
    state.config.data_root.join("storage").join("artifacts")
}

/// GET /api/v4/recordings — every session artifact dir that carries a
/// recording (mp4/webm) and/or a HAR, metadata-only.
pub async fn list_recordings(State(state): State<Arc<ControlPlaneState>>) -> ApiResult {
    let root = artifacts_root(&state);
    let mut items: Vec<Value> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&root) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let Some(session_id) = name.strip_prefix("session-") else {
                continue;
            };
            let mut item = json!({
                "sessionId": session_id,
                "recording": Value::Null,
                "hasHar": false,
            });
            let mut changed = false;
            if let Ok(files) = std::fs::read_dir(entry.path()) {
                for f in files.flatten() {
                    let fname = f.file_name().to_string_lossy().to_string();
                    if fname.starts_with("recording.") {
                        let ext = fname.strip_prefix("recording.").unwrap_or("mp4");
                        let size = f.metadata().map(|m| m.len()).unwrap_or(0);
                        item["recording"] = json!({ "ext": ext, "sizeBytes": size });
                        changed = true;
                    } else if fname == "network.har" {
                        let size = f.metadata().map(|m| m.len()).unwrap_or(0);
                        item["harSizeBytes"] = json!(size);
                        item["hasHar"] = json!(true);
                        changed = true;
                    }
                }
            }
            if changed {
                items.push(item);
            }
        }
    }
    items.sort_by(|a, b| {
        a["sessionId"]
            .as_str()
            .unwrap_or("")
            .cmp(b["sessionId"].as_str().unwrap_or(""))
    });
    let total = items.len();
    ok(json!({ "items": items, "totalItems": total }))
}

/// GET /api/v4/recordings/{session}/video — the MP4/WebM bytes.
pub async fn recording_video(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session): AxumPath<String>,
) -> impl IntoResponse {
    let Ok(store) = store_of(&state) else {
        return not_found("recording").into_response();
    };
    for ext in ["mp4", "webm"] {
        if let Ok(bytes) =
            store.read_artifact(&format!("session-{session}"), &format!("recording.{ext}"))
        {
            let mime = if ext == "mp4" {
                "video/mp4"
            } else {
                "video/webm"
            };
            return (
                [(axum::http::header::CONTENT_TYPE, mime.to_string())],
                bytes,
            )
                .into_response();
        }
    }
    not_found("recording").into_response()
}

/// GET /api/v4/recordings/{session}/har — the collector's HAR 1.2 verbatim.
pub async fn recording_har(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session): AxumPath<String>,
) -> impl IntoResponse {
    let Ok(store) = store_of(&state) else {
        return not_found("har").into_response();
    };
    match store.read_artifact(&format!("session-{session}"), "network.har") {
        Ok(bytes) => (
            [(
                axum::http::header::CONTENT_TYPE,
                "application/har+json".to_string(),
            )],
            bytes,
        )
            .into_response(),
        Err(_) => not_found("har").into_response(),
    }
}

/// GET /api/v4/recordings/{session}/har-summary — the REDACTED summary:
/// entry count, per-host request counts, total bytes. No URLs, no
/// headers, no bodies (host-only redaction, approvals/secrets precedent).
pub async fn recording_har_summary(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session): AxumPath<String>,
) -> ApiResult {
    let Ok(store) = store_of(&state) else {
        return Err(not_found("har"));
    };
    let bytes = store
        .read_artifact(&format!("session-{session}"), "network.har")
        .map_err(|_| not_found("har"))?;
    let har: Value = serde_json::from_slice(&bytes).map_err(|e| {
        (
            axum::http::StatusCode::BAD_REQUEST,
            axum::response::Json(json!({ "ok": false, "error": format!("har unreadable: {e}") })),
        )
    })?;
    let entries = har["log"]["entries"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut hosts: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
    let mut total_bytes = 0u64;
    let mut statuses: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
    for entry in &entries {
        let url = entry["request"]["url"].as_str().unwrap_or("");
        if let Some(host) = url
            .strip_prefix("http://")
            .or_else(|| url.strip_prefix("https://"))
            .and_then(|rest| rest.split('/').next())
            .and_then(|authority| authority.split(':').next())
        {
            *hosts.entry(host.to_string()).or_insert(0) += 1;
        }
        let status = entry["response"]["status"].as_u64().unwrap_or(0);
        *statuses.entry(status.to_string()).or_insert(0) += 1;
        total_bytes += entry["response"]["content"]["size"].as_u64().unwrap_or(0);
    }
    ok(json!({
        "sessionId": session,
        "entryCount": entries.len(),
        "totalResponseBytes": total_bytes,
        "hosts": hosts,
        "statusCounts": statuses,
        "redaction": "host-only: no URLs, headers, or bodies are exposed",
    }))
}

pub fn router() -> axum::Router<Arc<ControlPlaneState>> {
    axum::Router::new()
        .route("/api/v4/recordings", axum::routing::get(list_recordings))
        .route(
            "/api/v4/recordings/{session}/video",
            axum::routing::get(recording_video),
        )
        .route(
            "/api/v4/recordings/{session}/har",
            axum::routing::get(recording_har),
        )
        .route(
            "/api/v4/recordings/{session}/har-summary",
            axum::routing::get(recording_har_summary),
        )
}
