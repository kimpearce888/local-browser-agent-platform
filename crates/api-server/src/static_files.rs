//! M7-08 (ADR-063): static serving of the built UI (`ui/dist`) from the
//! api-server, with SPA fallback for client-side routes. Honest when
//! the dist directory is absent (a real 404 JSON that names the env
//! override — never a fake page). Path resolution refuses traversal
//! (`..`, absolute, symlink escapes are simply not resolved — the file
//! must exist INSIDE the dist dir).

use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;
use std::path::{Path, PathBuf};

/// Resolve the dist directory: `LBAP_UI_DIST` wins; otherwise a few
/// conventional locations relative to the process CWD.
#[must_use]
pub fn ui_dist_dir() -> Option<PathBuf> {
    let candidates: Vec<PathBuf> = match std::env::var("LBAP_UI_DIST") {
        Ok(dir) if !dir.trim().is_empty() => vec![PathBuf::from(dir.trim())],
        _ => vec![
            PathBuf::from("ui/dist"),
            PathBuf::from("dist"),
            PathBuf::from("../ui/dist"),
            PathBuf::from("../../ui/dist"),
            PathBuf::from("../../dist"),
        ],
    };
    candidates
        .into_iter()
        .find(|d| d.join("index.html").is_file())
}

fn mime_for(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "map" => "application/json",
        _ => "application/octet-stream",
    }
}

/// Read a file INSIDE the dist dir; refuses anything that is not a
/// regular file directly under it (no traversal, no absolute paths).
fn read_dist_file(dist: &Path, rel: &str) -> Option<(Vec<u8>, &'static str)> {
    // Strip the leading slash FIRST, then refuse traversal — request
    // paths are absolute by definition, the resolved file must stay
    // inside the dist dir.
    let rel = rel.trim_start_matches('/');
    if rel.contains("..") || rel.contains('\\') || rel.is_empty() {
        return None;
    }
    let full = dist.join(rel);
    let canonical_dist = dist.canonicalize().ok()?;
    let canonical = full.canonicalize().ok()?;
    if !canonical.starts_with(&canonical_dist) || !canonical.is_file() {
        return None;
    }
    std::fs::read(&canonical)
        .ok()
        .map(|data| (data, mime_for(&canonical.display().to_string())))
}

/// The SPA fallback handler: serve the requested dist asset, fall back
/// to index.html for client-side routes, and answer honestly (real 404
/// JSON) when no dist exists.
pub async fn spa_fallback(request: axum::extract::Request) -> Response {
    let path = request.uri().path().to_string();
    let Some(dist) = ui_dist_dir() else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({
                "error": "UI dist not found — build the UI (pnpm --dir ui build) or set LBAP_UI_DIST",
                "path": path,
            })),
        )
            .into_response();
    };
    // Exact asset first (skip API-looking paths — those are real 404s).
    if !path.starts_with("/api/") && !path.starts_with("/healthz") {
        if let Some((data, mime)) = read_dist_file(&dist, &path) {
            return (StatusCode::OK, [(header::CONTENT_TYPE, mime)], data).into_response();
        }
        // SPA fallback: client-side routes render index.html.
        if !path.contains('.') {
            if let Some((data, mime)) = read_dist_file(&dist, "index.html") {
                return (StatusCode::OK, [(header::CONTENT_TYPE, mime)], data).into_response();
            }
        }
    }
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "error": "not found", "path": path })),
    )
        .into_response()
}
