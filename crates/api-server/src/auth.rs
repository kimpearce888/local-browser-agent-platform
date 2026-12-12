//! Lean single-user local API-key auth (M11-01): the multi-user SaaS IAM
//! plane (ADR-043/047) is gone — a local-first single-operator deployment
//! needs at most ONE shared key, never a user/team/token directory.
//!
//! Semantics:
//! - OFF by default: with no `LBAP_API_KEY` configured every request
//!   passes (loopback dev, zero friction).
//! - When `LBAP_API_KEY` is set (any non-empty value — e.g. minted by
//!   `GET /api/v1/local-api-key` in M11-02) the middleware enforces:
//!   * `/api/v4/*` ALWAYS requires `X-Browser-Use-API-Key: <key>`
//!     (or `Authorization: Bearer <key>`) — even from loopback, so an
//!     exposed SDK/MCP surface is gated the same way the UI is.
//!   * every OTHER route requires the key only from NON-loopback peers
//!     (LAN/exposure protection); loopback UI traffic stays frictionless.
//! - Refusals are plain `401` JSON naming the exact header expected —
//!   no audit chain, no scopes, no user rows to migrate.

use axum::{
    extract::State,
    http::{Request, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use std::net::IpAddr;
use std::sync::Arc;

use crate::queries::ControlPlaneState;

/// The header the Studio, SDK, CLI and MCP clients present.
pub const API_KEY_HEADER: &str = "x-browser-use-api-key";

/// A locally-scoped API key: `buse_` prefix + 32 bytes of CSPRNG
/// base62 — the same entropy class the removed IAM token generator
/// used, without any server-side token row (the operator holds it).
///
/// M13-02 (D21): the seed comes from the OS CSPRNG via `getrandom` on
/// EVERY platform. The old `/dev/urandom` + time/pid fallback silently
/// produced 24 zero bytes on Windows (no `/dev/urandom` there), so a
/// Windows key carried only 8 bytes of entropy in a 32-byte coat.
pub fn generate_local_api_key() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut seed = [0u8; 32];
    // getrandom routes to getrandom(2)/arc4random_buf on Unix,
    // BCryptGenRandom on Windows, SecRandomCopyBytes on macOS — a failure
    // means the OS entropy source is broken and minting a weak key would
    // be a lie, so it panics loudly instead.
    getrandom::fill(&mut seed).expect("OS CSPRNG unavailable; refusing to mint a key");
    let buf: Vec<u8> = seed
        .iter()
        .map(|b| ALPHABET[(*b as usize) % ALPHABET.len()])
        .collect();
    format!("buse_{}", String::from_utf8_lossy(&buf))
}

/// M13-02 (D21): 1,000 minted keys are all full-length and unique —
/// full 32-byte CSPRNG entropy (the Windows zero-padded fallback left
/// only the first 8 bytes varying).
#[cfg(test)]
mod key_entropy_tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn minted_keys_are_unique_and_full_length() {
        let mut seen = HashSet::with_capacity(1_000);
        for _ in 0..1_000 {
            let key = generate_local_api_key();
            assert!(key.starts_with("buse_"));
            // "buse_" + one base62 char per seed byte = 5 + 32.
            assert_eq!(key.len(), 5 + 32, "full-length key: {key}");
            assert!(seen.insert(key), "key collision — entropy is broken");
        }
    }
}

/// Whether the middleware enforces anything at all.
pub fn auth_enabled(state: &ControlPlaneState) -> bool {
    live_key(state).is_some()
}

/// The LIVE key (rotate swaps it without a restart).
pub fn live_key(state: &ControlPlaneState) -> Option<String> {
    state
        .api_key
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Middleware: the single gate over the whole control-plane router.
pub async fn authorize(
    State(state): State<Arc<ControlPlaneState>>,
    req: Request<axum::body::Body>,
    next: Next,
) -> Response {
    let Some(expected) = live_key(&state) else {
        return next.run(req).await; // OFF — no key configured.
    };

    let path = req.uri().path();
    // Capability URLs (M2-07): the share token IS the credential — the
    // holder must reach a shared page WITHOUT the operator key, and a
    // revoked share must answer the route's own 404, not the gate's 401
    // (the acceptance audit's separate-context fetch hit exactly that).
    if path.starts_with("/api/v4/share/") {
        return next.run(req).await;
    }
    let is_v4 = path.starts_with("/api/v4");
    // Peer address rides the request extensions (set by
    // into_make_service_with_connect_info, which stores the WRAPPED
    // `ConnectInfo<SocketAddr>` — read both forms so the loopback trust
    // actually applies to real served traffic). ABSENT (oneshot tests,
    // embedders) = treated as non-loopback — strict is the safe default
    // for an enabled gate.
    let peer_ip: Option<IpAddr> = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|ci| ci.0.ip())
        .or_else(|| {
            req.extensions()
                .get::<std::net::SocketAddr>()
                .map(|sa| sa.ip())
        });
    let is_loopback = peer_ip.is_some_and(|ip| ip.is_loopback());

    // Media elements (<video src>, <img>, browser navigation, <a download>)
    // bypass fetch() and cannot attach custom headers — accept the key as
    // a query param, but ONLY on the byte-streaming media paths (M11 audit:
    // a bare src 401'd under an enabled gate; M13-01 D6/D7 extend the same
    // exception to the workspace downloads, the archive stream and the
    // .har download, which previously 401'd from the operator's own UI).
    let is_media = (path.contains("/recordings/")
        && (path.ends_with("/video") || path.ends_with("/har")))
        || (path.contains("/workspaces/")
            && (path.ends_with("/download") || path.ends_with("/archive.zip")));
    let query_key = if is_media {
        req.uri().query().and_then(|q| {
            q.split('&').find_map(|kv| {
                let (k, v) = kv.split_once('=')?;
                (k == "key").then(|| v.to_string())
            })
        })
    } else {
        None
    };
    let presented = query_key.or_else(|| {
        req.headers()
            .get(API_KEY_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.trim().to_string())
            .or_else(|| {
                req.headers()
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.strip_prefix("Bearer "))
                    .map(|v| v.trim().to_string())
            })
    });

    let ok = presented.as_deref() == Some(expected.as_str());
    if ok || (!is_v4 && is_loopback) {
        next.run(req).await
    } else {
        (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({
                "error": "unauthorized",
                "hint": format!("present the {API_KEY_HEADER} header (GET /api/v1/local-api-key)"),
            })),
        )
            .into_response()
    }
}

/// Resolved auth configuration for one server boot.
#[derive(Clone, Debug, Default)]
pub struct AuthConfig {
    /// `Some(key)` = enforcement ON (see [`authorize`]); `None` = OFF.
    pub api_key: Option<String>,
}

impl AuthConfig {
    /// OFF — the default for tests and loopback dev.
    pub fn off() -> Self {
        Self { api_key: None }
    }

    /// ON with an explicit key (env `LBAP_API_KEY`, or the key minted
    /// by `/api/v1/local-api-key` and persisted in the control-plane db).
    pub fn with_key(key: impl Into<String>) -> Self {
        Self {
            api_key: Some(key.into()),
        }
    }

    /// From the environment: any non-empty `LBAP_API_KEY` turns the
    /// gate ON. There is no other opt-in — the SaaS flag zoo is gone.
    pub fn from_env() -> Self {
        match std::env::var("LBAP_API_KEY") {
            Ok(k) if !k.trim().is_empty() => Self::with_key(k.trim()),
            _ => Self::off(),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::control_plane_router_in;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    /// Boot a keyed control plane WITHOUT env races: the key is written
    /// into the kv store first; `control_plane_router_in` reads it at
    /// boot (`boot_key`) and turns the gate ON.
    async fn keyed_app(key: &str) -> axum::Router {
        let dir = tempfile::tempdir().expect("tmpdir");
        let db = storage::Db::open(&dir.path().join("control_plane.sqlite")).expect("db");
        storage::migrations::apply(&db).expect("migrations");
        storage::LocalConfig::set(&db, crate::providers::LOCAL_API_KEY_CONFIG, key)
            .expect("kv set");
        drop(db);
        // NOTE: tempdir lives until the end of the fn; the router opened
        // its own handle on the same path — keep the dir alive by leaking
        // it (test-scoped only).
        let path = dir.path().to_path_buf();
        std::mem::forget(dir);
        control_plane_router_in(path).expect("router")
    }

    #[tokio::test]
    async fn v4_requires_the_key_even_on_loopback() {
        let app = keyed_app("buse_test_key_0001").await;
        let res = app
            .oneshot(
                Request::get("/api/v4/sessions")
                    .header("x-browser-use-api-key", "wrong")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn v4_accepts_the_header_key_on_loopback() {
        let app = keyed_app("buse_test_key_0002").await;
        let res = app
            .oneshot(
                Request::get("/api/v4/sessions")
                    .header("x-browser-use-api-key", "buse_test_key_0002")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
    }

    /// M13-01 (D6/D7): media byte paths accept `?key=` — archive.zip,
    /// workspace file downloads (path AND by-id forms) and the .har
    /// download; other /api/v4 paths still reject the query key.
    #[tokio::test]
    async fn media_paths_accept_the_query_key() {
        let key = "buse_test_key_0003";
        let media_paths = [
            "/api/v4/workspaces/00000000-0000-7000-8000-000000000001/archive.zip",
            "/api/v4/workspaces/00000000-0000-7000-8000-000000000001/files/download?path=outputs/x.html",
            "/api/v4/workspaces/00000000-0000-7000-8000-000000000001/files/00000000-0000-7000-8000-000000000009/download",
            "/api/v4/recordings/00000000-0000-7000-8000-000000000001/har",
            "/api/v4/recordings/00000000-0000-7000-8000-000000000001/video",
        ];
        for path in media_paths {
            let app = keyed_app(key).await;
            let url = format!("{path}&key={key}");
            let res = app
                .oneshot(Request::get(&url).body(Body::empty()).unwrap())
                .await
                .unwrap();
            // The gate passed (NOT 401); the route itself may 404 for the
            // nonexistent ids — the auth contract is what this asserts.
            assert_ne!(
                res.status(),
                StatusCode::UNAUTHORIZED,
                "gate leaked on {path}"
            );
        }
        let app = keyed_app(key).await;
        let res = app
            .oneshot(
                Request::get(format!("/api/v4/sessions?key={key}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            StatusCode::UNAUTHORIZED,
            "query key must NOT work on non-media v4 paths"
        );
    }
}
