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
pub fn generate_local_api_key() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut seed = [0u8; 32];
    if read_urandom(&mut seed).is_err() {
        // Last-resort: time + pid mix (never expected on Linux).
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        seed[..8].copy_from_slice(&now.as_nanos().to_le_bytes()[..8]);
    }
    let buf: Vec<u8> = seed
        .iter()
        .map(|b| ALPHABET[(*b as usize) % ALPHABET.len()])
        .collect();
    format!("buse_{}", String::from_utf8_lossy(&buf))
}

fn read_urandom(buf: &mut [u8]) -> std::io::Result<()> {
    use std::io::Read;
    let mut f = std::fs::File::open("/dev/urandom")?;
    f.read_exact(buf)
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

    // Media elements (<video src>) bypass fetch() and cannot attach
    // custom headers — accept the key as a query param, but ONLY on the
    // recordings playback path (a bare src 401'd under an enabled gate).
    let query_key = if path.contains("/recordings/") && path.ends_with("/video") {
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
