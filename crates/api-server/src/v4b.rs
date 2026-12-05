//! Cloud V4 Compatibility API — second half (M2-02, ADR-023): workspaces
//! with physical file IO, browsers, profiles, network policies,
//! extensions, integrations/wallet and the local feedback sink.
//!
//! The first half (runs, sessions, queue, share) lives in `v4.rs`; this
//! module's handlers are re-exported there so `v4::router()` stays the
//! single mount point.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::multipart::Multipart;
use axum::extract::{Path as AxumPath, Query as AxumQuery, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Json;
use serde_json::{json, Value};

use core_domain::{FileProvenance, LbapId, SessionState};
use storage::{
    ExtensionStore, FeedbackStore, NetworkPolicyStore, ProfileStore, SessionStore, WorkspaceStore,
};

use crate::queries::ControlPlaneState;
use crate::v4::{err, not_found, ok, parse_id, project_id, ApiResult};
use storage::ChromeKind;

// ------------------------------------------------------------- workspaces

fn workspace_root(state: &ControlPlaneState, workspace_id: LbapId) -> std::path::PathBuf {
    state
        .config
        .data_root
        .join("workspaces")
        .join(workspace_id.to_string())
}

fn workspace_json(w: &storage::WorkspaceRow) -> Value {
    json!({
        "id": w.id.to_string(),
        "name": w.name,
        "archived": w.archived,
        "createdAt": w.created_at,
        "updatedAt": w.updated_at,
    })
}

fn file_json(f: &storage::WorkspaceFileRow, url_base: &str) -> Value {
    json!({
        "path": f.path,
        "size": f.size,
        "lastModified": f.created_at,
        "url": format!("{url_base}/api/v4/workspaces/{}/files/download?path={}", f.workspace_id, urlencode(&f.path)),
    })
}

fn urlencode(raw: &str) -> String {
    let mut out = String::new();
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub async fn create_workspace(
    State(state): State<Arc<ControlPlaneState>>,
    body: Option<Json<Value>>,
) -> ApiResult {
    // Body is optional: v4 allows an unnamed workspace (pre-run staging).
    let name = body.and_then(|Json(b)| {
        b.get("name")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| b.as_str().map(String::from))
    });
    let w = WorkspaceStore::create_default(&state.db, None, name.as_deref().or(Some("workspace")))
        .map_err(err)?;
    // Physical staged directory exists from creation — pre-run staging
    // writes here before any session binds the workspace.
    std::fs::create_dir_all(workspace_root(&state, w.id)).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": format!("workspace dir: {e}")})),
        )
    })?;
    ok(workspace_json(&w))
}

pub async fn get_workspace(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(workspace_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&workspace_id)?;
    match WorkspaceStore::get(&state.db, id).map_err(err)? {
        Some(w) => ok(workspace_json(&w)),
        None => Err(not_found("workspace")),
    }
}

pub async fn update_workspace(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(workspace_id): AxumPath<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let id = parse_id(&workspace_id)?;
    let name = body.get("name").and_then(Value::as_str);
    let archived = body.get("archived").and_then(Value::as_bool);
    let w = WorkspaceStore::update(&state.db, id, name.map(Some), archived).map_err(err)?;
    ok(workspace_json(&w))
}

pub async fn delete_workspace(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(workspace_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&workspace_id)?;
    let deleted = WorkspaceStore::delete(&state.db, id).map_err(err)?;
    if !deleted {
        return Err(not_found("workspace"));
    }
    // Physical bytes follow the registry row.
    let root = workspace_root(&state, id);
    if root.exists() {
        std::fs::remove_dir_all(&root).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": format!("workspace dir cleanup: {e}")})),
            )
        })?;
    }
    ok(json!({"deleted": true}))
}

pub async fn list_workspace_files(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(workspace_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&workspace_id)?;
    WorkspaceStore::get(&state.db, id)
        .map_err(err)?
        .ok_or_else(|| not_found("workspace"))?;
    let files = WorkspaceStore::list_files(&state.db, id).map_err(err)?;
    let url_base = ""; // same-origin relative link
    let items: Vec<Value> = files.iter().map(|f| file_json(f, url_base)).collect();
    ok(json!({"files": items, "total": items.len()}))
}

pub async fn get_workspace_size(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(workspace_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&workspace_id)?;
    let size = WorkspaceStore::size(&state.db, id).map_err(err)?;
    ok(json!({"usedBytes": size.used_bytes, "maxBytes": size.max_bytes}))
}

pub async fn delete_workspace_file(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(workspace_id): AxumPath<String>,
    AxumQuery(query): AxumQuery<HashMap<String, String>>,
) -> ApiResult {
    let id = parse_id(&workspace_id)?;
    let path = query.get("path").ok_or_else(|| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": "path query parameter is required"})),
        )
    })?;
    let removed = WorkspaceStore::remove_file(&state.db, id, path).map_err(err)?;
    if !removed {
        return Err(not_found("file"));
    }
    // The physical file goes too (best effort; the registry is authoritative).
    let physical = workspace_root(&state, id).join(path);
    if physical.is_file() {
        let _ = std::fs::remove_file(&physical);
    }
    ok(json!({"deleted": true, "path": path}))
}

/// LBAP-local byte sink targeted by `WorkspaceFileInfo.url`.
pub async fn download_workspace_file(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(workspace_id): AxumPath<String>,
    AxumQuery(query): AxumQuery<HashMap<String, String>>,
) -> Result<axum::response::Response, (StatusCode, Json<Value>)> {
    use axum::response::Response;
    let id = parse_id(&workspace_id)?;
    let path = query.get("path").ok_or_else(|| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": "path query parameter is required"})),
        )
    })?;
    let row = WorkspaceStore::get_file(&state.db, id, path)
        .map_err(err)?
        .ok_or_else(|| not_found("file"))?;
    let physical = workspace_root(&state, id).join(&row.path);
    let bytes = std::fs::read(&physical).map_err(|e| {
        (
            StatusCode::NOT_FOUND,
            Json(json!({"error": format!("file bytes unreadable: {e}")})),
        )
    })?;
    let content_type = row
        .content_type
        .clone()
        .unwrap_or_else(|| "application/octet-stream".to_string());
    let mut response = Response::builder()
        .status(StatusCode::OK)
        .header("content-type", content_type)
        .header("content-length", bytes.len());
    response = response.header(
        "content-disposition",
        format!(
            "attachment; filename=\"{}\"",
            row.path.rsplit('/').next().unwrap_or("file")
        ),
    );
    response.body(axum::body::Body::from(bytes)).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": format!("body: {e}")})),
        )
    })
}

/// Multipart upload (v4 `POST /workspaces/{id}/files/upload`): bytes are
/// written to the staged directory and registered with provenance=upload.
/// Fields: `path` (optional; defaults to the file name) + file part(s).
pub async fn upload_workspace_files(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(workspace_id): AxumPath<String>,
    headers: axum::http::HeaderMap,
    request: axum::extract::Request,
) -> ApiResult {
    let content_type = request
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    if content_type.starts_with("multipart/") {
        let multipart = <axum::extract::Multipart as axum::extract::FromRequest<()>>::from_request(
            request,
            &(),
        )
        .await
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": format!("multipart: {e}")})),
            )
        })?;
        let wid = parse_id(&workspace_id)?;
        return upload_workspace_files_multipart(state, wid, multipart).await;
    }
    // Cloud V4 contract (`application/json`): the presign flow. The SDK
    // requests upload URLs, then PUTs each file's bytes to `uploadUrl`.
    let bytes = axum::body::to_bytes(request.into_body(), 4 * 1024 * 1024)
        .await
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": format!("body: {e}")})),
            )
        })?;
    let host = headers
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("127.0.0.1")
        .to_string();
    let wid = parse_id(&workspace_id)?;
    presign_uploads(state, wid, &bytes, &host).await
}

/// Presign handler (Cloud V4 `WorkspaceFileUploadRequest`/`...Response`).
/// Each item id is registered immediately as a not-yet-filled row so it
/// can be attached to a run; the bytes land via the PUT object sink.
async fn presign_uploads(
    state: Arc<ControlPlaneState>,
    id: LbapId,
    bytes: &[u8],
    host: &str,
) -> ApiResult {
    let body: Value = serde_json::from_slice(bytes).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": format!("json body: {e}")})),
        )
    })?;
    let allow_overrides = body
        .get("allowOverrides")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let files = body
        .get("files")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"error": "files array is required"})),
            )
        })?
        .clone();
    let mut items: Vec<Value> = Vec::new();
    for f in files {
        let name = f
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({"error": "each file needs a name"})),
                )
            })?
            .to_string();
        // Sanitize to a safe relative name (basename; no traversal).
        let stored_name = name.rsplit('/').next().unwrap_or(&name).to_string();
        let content_type = f
            .get("contentType")
            .and_then(Value::as_str)
            .map(String::from)
            .unwrap_or_else(|| "application/octet-stream".to_string());
        let declared_size = f.get("size").and_then(Value::as_i64).ok_or_else(|| {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"error": "each file needs a size"})),
            )
        })?;
        let existing = WorkspaceStore::get_file(&state.db, id, &stored_name).map_err(err)?;
        if existing.is_some() && !allow_overrides {
            return Err((
                StatusCode::CONFLICT,
                Json(
                    json!({"error": format!("{stored_name} already exists and allowOverrides is false")}),
                ),
            ));
        }
        let will_override = existing.is_some();
        let row = WorkspaceStore::create_presigned(
            &state.db,
            id,
            &stored_name,
            Some(&content_type),
            declared_size,
        )
        .map_err(err)?;
        let upload_url = format!(
            "http://{host}/api/v4/workspaces/{}/files/object/{}",
            id,
            urlencode(&stored_name)
        );
        items.push(json!({
            "id": row.id.to_string(),
            "name": name,
            "storedName": stored_name,
            "path": stored_name,
            "willOverride": will_override,
            "uploadUrl": upload_url,
        }));
    }
    ok(json!({"files": items}))
}

/// PUT target of `uploadUrl` (LBAP-local presign transport, ADR-024):
/// verifies the byte count against the presigned size, then pins the
/// real size + SHA-256 onto the registered row.
pub async fn put_workspace_object(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath((workspace_id, stored_name)): AxumPath<(String, String)>,
    _headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> ApiResult {
    let id = parse_id(&workspace_id)?;
    if stored_name.is_empty() || stored_name.contains("..") || stored_name.contains('/') {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "object name must be a safe single segment"})),
        ));
    }
    let row = WorkspaceStore::get_file(&state.db, id, &stored_name)
        .map_err(err)?
        .ok_or_else(|| not_found("presigned upload"))?;
    let content_length = body.len() as i64;
    if content_length != row.size {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": format!(
                    "presigned for {} bytes, got {} — upload rejected",
                    row.size, content_length
                )
            })),
        ));
    }
    let physical = workspace_root(&state, id).join(&stored_name);
    if let Some(parent) = physical.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": format!("staging dir: {e}")})),
            )
        })?;
    }
    std::fs::write(&physical, &body).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": format!("write: {e}")})),
        )
    })?;
    let sha = {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(&body);
        let digest = hasher.finalize();
        digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    let finalized = WorkspaceStore::finalize_upload(&state.db, id, row.id, content_length, &sha)
        .map_err(err)?;
    ok(json!({
        "id": finalized.id.to_string(),
        "path": finalized.path,
        "size": finalized.size,
        "sha256": finalized.sha256,
    }))
}

async fn upload_workspace_files_multipart(
    state: Arc<ControlPlaneState>,
    id: LbapId,
    mut multipart: Multipart,
) -> ApiResult {
    let mut uploaded: Vec<Value> = Vec::new();
    let mut current_path: Option<String> = None;
    while let Some(field) = multipart.next_field().await.map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": format!("multipart: {e}")})),
        )
    })? {
        let name = field.name().unwrap_or("").to_string();
        if name == "path" {
            current_path = field.text().await.ok();
            continue;
        }
        if field.file_name().is_none() {
            continue;
        }
        let filename = field.file_name().unwrap_or("file").to_string();
        let target_path = current_path.take().unwrap_or_else(|| filename.clone());
        let content_type = field.content_type().map(str::to_string);
        let bytes = field.bytes().await.map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": format!("read: {e}")})),
            )
        })?;
        // Quota check happens inside add_file; write bytes first, and on
        // quota failure remove the orphan so the staged dir stays clean.
        let physical = workspace_root(&state, id).join(&target_path);
        if let Some(parent) = physical.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error": format!("staging dir: {e}")})),
                )
            })?;
        }
        std::fs::write(&physical, &bytes).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": format!("write: {e}")})),
            )
        })?;
        let sha = {
            use sha2::{Digest, Sha256};
            let mut hasher = Sha256::new();
            hasher.update(&bytes);
            let digest = hasher.finalize();
            digest
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        };
        let row = match WorkspaceStore::add_file(
            &state.db,
            id,
            &target_path,
            bytes.len() as i64,
            content_type.as_deref(),
            Some(&sha),
            FileProvenance::Upload,
        ) {
            Ok(row) => row,
            Err(quota_err) => {
                let _ = std::fs::remove_file(&physical);
                return Err(err(quota_err));
            }
        };
        uploaded.push(json!({
            "path": row.path,
            "size": row.size,
            "sha256": sha,
            "contentType": row.content_type,
        }));
    }
    ok(json!({"uploaded": uploaded, "total": uploaded.len()}))
}

// ------------------------------------------------------------- browsers

/// Create/update browser metadata JSON (the durable place browser-settings
/// fields live until their subsystem milestones land).
/// Browser settings persist as a string->string metadata map (the v4
/// `BrowserSessionView.metadata` the SDK models as `dict[str, str]`):
/// booleans become "true"/"false", numbers their decimal form, absent
/// entries stay absent.
fn browser_metadata(body: &Value) -> Value {
    let truthy = |key: &str| {
        body.get(key)
            .and_then(Value::as_bool)
            .unwrap_or(false)
            .to_string()
    };
    let mut meta = serde_json::Map::new();
    let mut insert = |key: &str, raw: Option<String>| {
        if let Some(v) = raw {
            meta.insert(key.to_string(), Value::String(v));
        }
    };
    insert(
        "profileId",
        body.get("profileId")
            .and_then(Value::as_str)
            .map(String::from),
    );
    insert(
        "networkPolicyId",
        body.get("networkPolicyId")
            .and_then(Value::as_str)
            .map(String::from),
    );
    insert(
        "browserScreenWidth",
        body.get("browserScreenWidth")
            .and_then(Value::as_i64)
            .map(|v| v.to_string()),
    );
    insert(
        "browserScreenHeight",
        body.get("browserScreenHeight")
            .and_then(Value::as_i64)
            .map(|v| v.to_string()),
    );
    insert("allowResizing", Some(truthy("allowResizing")));
    insert("pdfRendererEnabled", Some(truthy("pdfRendererEnabled")));
    insert("solveCaptchas", Some(truthy("solveCaptchas")));
    insert("enableRecording", Some(truthy("enableRecording")));
    if let Some(ids) = body.get("extensionIds").and_then(Value::as_array) {
        let joined: Vec<String> = ids
            .iter()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect();
        meta.insert("extensionIds".to_string(), Value::String(joined.join(",")));
    }
    Value::Object(meta)
}

/// v4 `BrowserSessionStatus` is a two-state view (active|stopped) over the
/// durable session graph: live or preparing = active; terminal = stopped.
fn browser_status(s: &storage::SessionRow) -> &'static str {
    if s.status.is_terminal() {
        "stopped"
    } else {
        "active"
    }
}

fn browser_session_view(s: &storage::SessionRow) -> Value {
    let metadata = s.metadata.clone().unwrap_or_else(|| json!({}));
    let started_at = s.created_at.clone();
    json!({
        "id": s.id.to_string(),
        "status": browser_status(s),
        "liveUrl": Value::Null,
        "cdpUrl": Value::Null,
        "timeoutAt": started_at,
        "startedAt": started_at,
        "finishedAt": if s.status.is_terminal() { Some(s.updated_at.clone()) } else { None },
        "proxyUsedMb": "0.00",
        "proxyCost": "0.00",
        "browserCost": "0.00",
        "agentSessionId": s.id.to_string(),
        "recordingUrl": Value::Null,
        "recordingAvailable": false,
        "metadata": metadata,
        "extensions": [],
    })
}

pub async fn create_browser_session(
    State(state): State<Arc<ControlPlaneState>>,
    body: Option<Json<Value>>,
) -> ApiResult {
    let Json(body) = body.unwrap_or(Json(json!({})));
    let metadata = browser_metadata(&body);
    let s = SessionStore::create_with_context(&state.db, project_id(), None, None, Some(&metadata))
        .map_err(err)?;
    ok(browser_session_view(&s))
}

pub async fn list_browser_sessions(
    State(state): State<Arc<ControlPlaneState>>,
    AxumQuery(query): AxumQuery<HashMap<String, String>>,
) -> ApiResult {
    let sessions = SessionStore::list(&state.db, Some(project_id()), 500).map_err(err)?;
    let limit = query
        .get("pageSize")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(20);
    let page = query
        .get("pageNumber")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(1)
        .max(1);
    let total = sessions.len();
    let start = (((page - 1) as usize) * limit.max(1) as usize).min(total);
    let end = (start + limit.max(1) as usize).min(total);
    let items: Vec<Value> = sessions[start..end]
        .iter()
        .map(browser_session_view)
        .collect();
    ok(json!({
        "items": items,
        "totalItems": total,
        "pageNumber": page,
        "pageSize": limit,
    }))
}

pub async fn get_browser_session(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&session_id)?;
    match SessionStore::get(&state.db, id).map_err(err)? {
        Some(s) => ok(browser_session_view(&s)),
        None => Err(not_found("browser session")),
    }
}

pub async fn update_browser_session(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session_id): AxumPath<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let id = parse_id(&session_id)?;
    let action = body.get("action").and_then(Value::as_str).unwrap_or("stop");
    // v4 BrowserSessionUpdateAction: stop | pause | resume.
    let next = match action {
        "resume" | "start" => SessionState::Running,
        "pause" => SessionState::Dispatching,
        _ => SessionState::Cancelled,
    };
    let s = SessionStore::transition(&state.db, id, next).map_err(err)?;
    ok(browser_session_view(&s))
}

// DELETE /api/v4/browsers/{id} intentionally absent: the vendored v4
// surface deletes browser sessions through /sessions/{id} (one durable
// truth); `update_browser_session action=stop` is the stop verb.

pub async fn list_browser_downloads(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&session_id)?;
    let session = SessionStore::get(&state.db, id)
        .map_err(err)?
        .ok_or_else(|| not_found("browser session"))?;
    // Downloads = agent-produced files (provenance=download) in the
    // session workspace; empty until the browser runtime produces files.
    let files = match session.workspace_id {
        Some(ws) => WorkspaceStore::list_files(&state.db, ws)
            .map_err(err)?
            .iter()
            .filter(|f| f.provenance == FileProvenance::Download)
            .map(|f| {
                json!({
                    "path": f.path,
                    "size": f.size,
                    "lastModified": f.created_at,
                    "url": format!("/api/v4/workspaces/{}/files/download?path={}", ws, f.path),
                })
            })
            .collect::<Vec<_>>(),
        None => Vec::new(),
    };
    ok(json!({
        "files": files,
        "nextCursor": Value::Null,
        "hasMore": false,
    }))
}

pub async fn get_browser_proxy(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&session_id)?;
    SessionStore::get(&state.db, id)
        .map_err(err)?
        .ok_or_else(|| not_found("browser session"))?;
    // Real local state: LBAP ships direct connections until M2-06 adds
    // proxy providers.
    ok(json!({
        "mode": "direct",
        "country": Value::Null,
        "exitIp": Value::Null,
    }))
}

pub async fn update_browser_proxy(
    AxumPath(_session_id): AxumPath<String>,
    Json(_body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    Err((
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({
            "error": "proxy providers (managed/custom modes) arrive with M2-06",
            "plannedMilestone": "M2-06",
        })),
    ))
}

// ------------------------------------------------------------- profiles

fn profile_json(p: &storage::ProfileRow) -> Value {
    json!({
        "id": p.id.to_string(),
        "userId": Value::Null,
        "name": p.name,
        "lastUsedAt": p.last_used_at,
        "createdAt": p.created_at,
        "updatedAt": p.created_at,
        "cookieDomains": [],
    })
}

pub async fn list_profiles(
    State(state): State<Arc<ControlPlaneState>>,
    AxumQuery(query): AxumQuery<HashMap<String, String>>,
) -> ApiResult {
    let profiles = ProfileStore::list(&state.db).map_err(err)?;
    let limit = query
        .get("pageSize")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(20)
        .clamp(1, 100);
    let page = query
        .get("pageNumber")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(1)
        .max(1);
    let total = profiles.len();
    let start = (((page - 1) as usize) * limit as usize).min(total);
    let end = (start + limit as usize).min(total);
    let items: Vec<Value> = profiles[start..end].iter().map(profile_json).collect();
    ok(json!({
        "items": items,
        "totalItems": total,
        "pageNumber": page,
        "pageSize": limit,
    }))
}

pub async fn create_profile(
    State(state): State<Arc<ControlPlaneState>>,
    body: Option<Json<Value>>,
) -> ApiResult {
    let Json(body) = body.unwrap_or(Json(json!({})));
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("profile");
    let p = ProfileStore::create(&state.db, name, ChromeKind::ManagedChromium).map_err(err)?;
    ok(profile_json(&p))
}

pub async fn get_profile(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(profile_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&profile_id)?;
    match ProfileStore::get(&state.db, id).map_err(err)? {
        Some(p) => ok(profile_json(&p)),
        None => Err(not_found("profile")),
    }
}

pub async fn update_profile(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(profile_id): AxumPath<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let id = parse_id(&profile_id)?;
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("profile");
    let p = ProfileStore::rename(&state.db, id, name).map_err(err)?;
    ok(profile_json(&p))
}

pub async fn delete_profile(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(profile_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&profile_id)?;
    ProfileStore::delete(&state.db, id).map_err(err)?;
    ok(json!({"deleted": true}))
}

// ------------------------------------------------------------- network policies

/// v4 wraps domain lists as `{ "domains": [...] }` objects.
fn domain_list(domains: &[String]) -> Value {
    json!({ "domains": domains })
}

fn policy_json(p: &storage::NetworkPolicyRow) -> Value {
    json!({
        "id": p.id.to_string(),
        "name": p.name,
        "defaultAction": p.default_action,
        "allow": domain_list(&p.allow),
        "block": domain_list(&p.block),
        "version": p.version,
        "createdAt": p.created_at,
        "updatedAt": p.updated_at,
    })
}

/// Read a NetworkPolicyDomainList (or a bare array for tolerance) from a
/// request body.
fn read_domain_list(body: &Value, key: &str) -> Option<Vec<String>> {
    match body.get(key) {
        Some(Value::Array(items)) => Some(
            items
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect(),
        ),
        Some(obj) => obj.get("domains").and_then(Value::as_array).map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        }),
        None => None,
    }
}

pub async fn list_network_policies(
    State(state): State<Arc<ControlPlaneState>>,
    AxumQuery(query): AxumQuery<HashMap<String, String>>,
) -> ApiResult {
    let policies = NetworkPolicyStore::list(&state.db).map_err(err)?;
    let limit = query
        .get("pageSize")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(20)
        .clamp(1, 100);
    let page = query
        .get("pageNumber")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(1)
        .max(1);
    let total = policies.len();
    let start = (((page - 1) as usize) * limit as usize).min(total);
    let end = (start + limit as usize).min(total);
    let items: Vec<Value> = policies[start..end].iter().map(policy_json).collect();
    ok(json!({
        "items": items,
        "totalItems": total,
        "pageNumber": page,
        "pageSize": limit,
    }))
}

pub async fn create_network_policy(
    State(state): State<Arc<ControlPlaneState>>,
    Json(body): Json<Value>,
) -> ApiResult {
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"error": "name is required"})),
            )
        })?
        .to_string();
    let default_action = body
        .get("defaultAction")
        .and_then(Value::as_str)
        .unwrap_or("allow");
    let list = |key: &str| -> Vec<String> { read_domain_list(&body, key).unwrap_or_default() };
    let p = NetworkPolicyStore::create(
        &state.db,
        &name,
        default_action,
        &list("allow"),
        &list("block"),
    )
    .map_err(err)?;
    ok(policy_json(&p))
}

pub async fn get_network_policy(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(policy_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&policy_id)?;
    match NetworkPolicyStore::get(&state.db, id).map_err(err)? {
        Some(p) => ok(policy_json(&p)),
        None => Err(not_found("network policy")),
    }
}

pub async fn update_network_policy(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(policy_id): AxumPath<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let id = parse_id(&policy_id)?;
    let list = |key: &str| read_domain_list(&body, key);
    let p = NetworkPolicyStore::update(
        &state.db,
        id,
        body.get("name").and_then(Value::as_str),
        body.get("defaultAction").and_then(Value::as_str),
        list("allow").as_deref(),
        list("block").as_deref(),
    )
    .map_err(err)?;
    ok(policy_json(&p))
}

pub async fn delete_network_policy(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(policy_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&policy_id)?;
    let deleted = NetworkPolicyStore::delete(&state.db, id).map_err(err)?;
    if !deleted {
        return Err(not_found("network policy"));
    }
    ok(json!({"deleted": true}))
}

// ------------------------------------------------------------- extensions

pub async fn upload_extension(
    State(state): State<Arc<ControlPlaneState>>,
    mut multipart: Multipart,
) -> ApiResult {
    let mut zip_bytes: Option<Vec<u8>> = None;
    let mut declared_name: Option<String> = None;
    while let Some(field) = multipart.next_field().await.map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": format!("multipart: {e}")})),
        )
    })? {
        match field.name().unwrap_or("") {
            "name" => declared_name = Some(field.text().await.unwrap_or_default()),
            _ => {
                if field.file_name().is_some() {
                    let bytes = field.bytes().await.map_err(|e| {
                        (
                            StatusCode::BAD_REQUEST,
                            Json(json!({"error": format!("read: {e}")})),
                        )
                    })?;
                    zip_bytes = Some(bytes.to_vec());
                }
            }
        }
    }
    let bytes = zip_bytes.ok_or_else(|| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": "extension zip file part is required"})),
        )
    })?;
    // Real MV3 manifest read: name/version come from manifest.json inside
    // the zip; M2-05 adds permission review and zip hardening on top.
    let cursor = std::io::Cursor::new(&bytes);
    let mut archive = zip::ZipArchive::new(cursor).map_err(|e| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": format!("not a valid zip: {e}")})),
        )
    })?;
    let manifest: Value = archive
        .by_name("manifest.json")
        .ok()
        .and_then(|mut f| {
            let mut raw = String::new();
            std::io::Read::read_to_string(&mut f, &mut raw).ok()?;
            serde_json::from_str(&raw).ok()
        })
        .ok_or_else(|| {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"error": "manifest.json missing or unparseable"})),
            )
        })?;
    let name = declared_name
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            manifest
                .get("name")
                .and_then(Value::as_str)
                .map(String::from)
        })
        .ok_or_else(|| {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"error": "extension name required (declared or from manifest)"})),
            )
        })?;
    let version = manifest
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("0.0.0")
        .to_string();
    // SHA-256 pin (the M2-05 pinning primitive).
    let sha = {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        let digest = hasher.finalize();
        digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    let ext_dir = state.config.data_root.join("extensions");
    std::fs::create_dir_all(&ext_dir).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": format!("extensions dir: {e}")})),
        )
    })?;
    // Derive the physical path from a caller-chosen id (ADR-021 seam),
    // write the bytes, then register the row that pins them together.
    let ext_id = LbapId::generate();
    let physical = ext_dir.join(format!("{}.zip", ext_id));
    std::fs::write(&physical, &bytes).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": format!("zip write: {e}")})),
        )
    })?;
    let row = ExtensionStore::register_with_id(
        &state.db,
        ext_id,
        &name,
        &version,
        &sha,
        &physical.display().to_string(),
        bytes.len() as i64,
    )
    .map_err(err)?;
    ok(extension_json(&row))
}

fn extension_json(e: &storage::ExtensionRow) -> Value {
    json!({
        "id": e.id.to_string(),
        "name": e.name,
        "version": e.version,
        "sha256": e.sha256,
        "size": e.size,
        "enabled": e.enabled,
        "createdAt": e.created_at,
    })
}

pub async fn list_extensions(
    State(state): State<Arc<ControlPlaneState>>,
    AxumQuery(query): AxumQuery<HashMap<String, String>>,
) -> ApiResult {
    let exts = ExtensionStore::list(&state.db).map_err(err)?;
    let limit = query
        .get("pageSize")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(20)
        .clamp(1, 100);
    let page = query
        .get("pageNumber")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(1)
        .max(1);
    let total = exts.len();
    let start = (((page - 1) as usize) * limit as usize).min(total);
    let end = (start + limit as usize).min(total);
    let items: Vec<Value> = exts[start..end]
        .iter()
        .map(|e| {
            json!({
                "id": e.id.to_string(),
                "name": e.name,
                "version": e.version,
                "createdAt": e.created_at,
            })
        })
        .collect();
    ok(json!({
        "items": items,
        "totalItems": total,
        "pageNumber": page,
        "pageSize": limit,
    }))
}

pub async fn get_extension(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(extension_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&extension_id)?;
    match ExtensionStore::get(&state.db, id).map_err(err)? {
        Some(e) => ok(extension_json(&e)),
        None => Err(not_found("extension")),
    }
}

pub async fn delete_extension(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(extension_id): AxumPath<String>,
) -> ApiResult {
    let id = parse_id(&extension_id)?;
    let path = ExtensionStore::delete(&state.db, id).map_err(err)?;
    if path.is_none() {
        return Err(not_found("extension"));
    }
    if let Some(p) = path {
        let _ = std::fs::remove_file(&p);
    }
    ok(json!({"deleted": true}))
}

// ------------------------------------------------------------- integrations + wallet

/// Local integration catalog (ADR-023): LBAP runs local-only, so every
/// provider reports the true disconnected state. New providers appear as
/// the features that need them ship.
const INTEGRATION_CATALOG: &[(&str, &str, &str, &str)] = &[
    (
        "agentmail",
        "AgentMail",
        "Programmatic email inboxes for agents",
        "email",
    ),
    ("gmail", "Gmail", "Read and send through Gmail", "email"),
    (
        "github",
        "GitHub",
        "Repositories, issues and pull requests",
        "code",
    ),
    (
        "google-drive",
        "Google Drive",
        "Files and documents in Drive",
        "storage",
    ),
];

fn integration_json(provider: &str) -> Value {
    let entry = INTEGRATION_CATALOG
        .iter()
        .find(|(id, _, _, _)| *id == provider);
    let (display, description, category) = entry
        .map(|(_, d, desc, c)| ((*d).to_string(), (*desc).to_string(), (*c).to_string()))
        .unwrap_or_else(|| (provider.to_string(), String::new(), "other".to_string()));
    json!({
        "provider": provider,
        "display_name": display,
        "description": description,
        "icon_url": Value::Null,
        "category": category,
        "is_connected": false,
        "auth_type": "oauth",
        "is_popular": true,
    })
}

pub async fn list_integration_categories() -> impl IntoResponse {
    // SDK model: categories is a plain list of category id strings.
    Json(json!({
        "categories": ["email", "code", "storage"]
    }))
}

pub async fn list_integrations(
    AxumQuery(query): AxumQuery<HashMap<String, String>>,
) -> impl IntoResponse {
    let limit: i64 = query
        .get("limit")
        .and_then(|s| s.parse().ok())
        .unwrap_or(50);
    let offset: i64 = query
        .get("offset")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let all: Vec<Value> = INTEGRATION_CATALOG
        .iter()
        .map(|(id, _, _, _)| integration_json(id))
        .collect();
    let total = all.len() as i64;
    let start = (offset.max(0) as usize).min(all.len());
    let end = (start + limit.max(0) as usize).min(all.len());
    Json(json!({
        "integrations": &all[start..end],
        "total": total,
        "limit": limit,
        "offset": offset,
    }))
}

pub async fn integration_status(
    AxumPath(provider): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if !INTEGRATION_CATALOG
        .iter()
        .any(|(id, _, _, _)| *id == provider)
    {
        return Err(not_found("integration provider"));
    }
    // True local state: no cloud connections exist.
    Ok(Json(json!({"provider": provider, "is_connected": false})))
}

pub async fn authorize_integration(
    AxumPath(_provider): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    Err((
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({
            "error": "provider OAuth authorization requires an outbound identity; not available in local-only mode",
            "plannedMilestone": "M3",
        })),
    ))
}

pub async fn disconnect_integration(
    AxumPath(provider): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if !INTEGRATION_CATALOG
        .iter()
        .any(|(id, _, _, _)| *id == provider)
    {
        return Err(not_found("integration provider"));
    }
    // Honest conflict: there is no connection to disconnect.
    Err((
        StatusCode::CONFLICT,
        Json(json!({"error": "provider is not connected"})),
    ))
}

pub async fn stripe_link_status() -> impl IntoResponse {
    // Wallet status: real local state — no stripe link configured.
    Json(json!({
        "isConnected": false,
        "connectionId": Value::Null,
        "linkEmail": Value::Null,
        "mode": Value::Null,
    }))
}

// ------------------------------------------------------------- feedback sink

/// LBAP-local `POST /api/v4/feedback` (TODO M2-02; ADR-023): durable,
/// validated submissions tied to a run/session when provided.
pub async fn submit_feedback(
    State(state): State<Arc<ControlPlaneState>>,
    Json(body): Json<Value>,
) -> ApiResult {
    let run_id = match body.get("runId").and_then(Value::as_str) {
        Some(raw) => Some(parse_id(raw)?),
        None => None,
    };
    let session_id = match body.get("sessionId").and_then(Value::as_str) {
        Some(raw) => Some(parse_id(raw)?),
        None => None,
    };
    let f = FeedbackStore::create(
        &state.db,
        run_id,
        session_id,
        body.get("rating").and_then(Value::as_str),
        body.get("comment").and_then(Value::as_str),
        body.get("payload"),
    )
    .map_err(err)?;
    ok(json!({
        "id": f.id.to_string(),
        "createdAt": f.created_at,
        "received": true,
    }))
}
