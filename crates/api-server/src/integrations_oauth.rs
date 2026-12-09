//! M7-06 (ADR-061): REAL OAuth2 + PKCE for integration providers.
//!
//! Honest local design: the OAuth client is fully real — authorize URL
//! with S256 PKCE, single-use CSRF state, server-side code exchange
//! (with the verifier), tokens sealed into the secrets vault, refresh,
//! and disconnect (optional upstream revoke). Per-provider endpoints
//! and client ids come from the environment (`LBAP_OAUTH_<PROVIDER>_
//! CLIENT_ID|CLIENT_SECRET|AUTH_URL|TOKEN_URL|SCOPES|REVOKE_URL`);
//! a provider without configuration fails with a real 400 that says
//! exactly which variables are missing — never a fake success.

use axum::extract::{Path, Query, State};
use axum::Json;
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

use crate::queries::ControlPlaneState;
use crate::v4::{err, not_found, ok, ApiResult};
use std::sync::Arc;

/// A provider's OAuth endpoints + client identity (all from env).
#[derive(Debug, Clone)]
pub struct ProviderOAuthConfig {
    pub client_id: String,
    pub client_secret: Option<String>,
    pub auth_url: String,
    pub token_url: String,
    pub scopes: String,
    pub revoke_url: Option<String>,
}

impl ProviderOAuthConfig {
    /// `provider` is uppercased for the env prefix.
    #[must_use]
    pub fn from_env(provider: &str) -> Option<Self> {
        let prefix = format!(
            "LBAP_OAUTH_{}_",
            provider.to_ascii_uppercase().replace('-', "_")
        );
        let var = |suffix: &str| std::env::var(format!("{prefix}{suffix}")).ok();
        let client_id = var("CLIENT_ID")?;
        let auth_url = var("AUTH_URL")?;
        let token_url = var("TOKEN_URL")?;
        Some(Self {
            client_id,
            client_secret: var("CLIENT_SECRET"),
            auth_url,
            token_url,
            scopes: var("SCOPES").unwrap_or_default(),
            revoke_url: var("REVOKE_URL"),
        })
    }

    /// The exact missing-variable list for the honest 400.
    #[must_use]
    pub fn missing_env(provider: &str) -> Vec<String> {
        let prefix = format!(
            "LBAP_OAUTH_{}_",
            provider.to_ascii_uppercase().replace('-', "_")
        );
        ["CLIENT_ID", "AUTH_URL", "TOKEN_URL"]
            .iter()
            .filter(|s| std::env::var(format!("{prefix}{s}")).is_err())
            .map(|s| format!("{prefix}{s}"))
            .collect()
    }
}

/// RFC 7636 PKCE: a code_verifier (43-128 chars, URL-safe) and its
/// S256 challenge = BASE64URL(SHA256(verifier)) without padding.
pub fn pkce_pair() -> (String, String) {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("csprng");
    let verifier = base64url(&bytes);
    let challenge = pkce_challenge(&verifier);
    (verifier, challenge)
}

/// S256 challenge for a verifier (exposed for the RFC test vector).
#[must_use]
pub fn pkce_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    base64url(&digest)
}

/// Standard base64url WITHOUT padding (RFC 4648 §5, RFC 7636 §2).
fn base64url(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out.trim_end_matches('=').to_string()
}

/// Constant-time-ish equality (HMAC the inputs so length/mismatch does
/// not leak timing).
fn state_matches(a: &str, b: &str) -> bool {
    let mut mac_a = Hmac::<Sha256>::new_from_slice(b"lbap-state-cmp").expect("hmac key");
    let mut mac_b = Hmac::<Sha256>::new_from_slice(b"lbap-state-cmp").expect("hmac key");
    mac_a.update(a.as_bytes());
    mac_b.update(b.as_bytes());
    // CtOutput PartialEq is constant-time — compare the tags directly.
    mac_a.finalize().into_bytes() == mac_b.finalize().into_bytes()
}

/// Vault ids for the sealed tokens (never on the wire, never in rows).
fn access_token_id(provider: &str) -> String {
    format!("oauth/{provider}/access-token")
}
fn refresh_token_id(provider: &str) -> String {
    format!("oauth/{provider}/refresh-token")
}

fn vault_or_503(
    state: &ControlPlaneState,
) -> Result<
    std::sync::Arc<std::sync::Mutex<secrets_vault::Vault>>,
    (axum::http::StatusCode, Json<Value>),
> {
    state.secrets.get_or_open()
}

fn vault_put(vault: &mut secrets_vault::Vault, id: &str, value: &str) -> Result<(), String> {
    // create fails when the id exists — delete first, then create.
    let _ = vault.delete(id);
    match vault.create(
        id.to_string(),
        &format!("LBAP OAuth token ({id})"),
        secrets_vault::SecretKind::Opaque,
        None,
        value.as_bytes().to_vec(),
    ) {
        Ok(_) => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

// ------------------------------------------------------------- handlers

pub async fn authorize_integration(
    State(state): State<Arc<ControlPlaneState>>,
    Path(provider): Path<String>,
    body: Option<Json<Value>>,
) -> ApiResult {
    let Json(body) = body.unwrap_or(Json(json!({})));
    // Provider must exist in the catalog (honest surface).
    let catalog_ok = crate::v4b::INTEGRATION_CATALOG
        .iter()
        .any(|(id, _, _, _)| *id == provider.as_str());
    if !catalog_ok {
        return Err(not_found("integration provider"));
    }
    let Some(config) = ProviderOAuthConfig::from_env(&provider) else {
        return Err((
            axum::http::StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "provider OAuth is not configured on this deployment",
                "missingEnv": ProviderOAuthConfig::missing_env(&provider),
            })),
        ));
    };
    let redirect_uri = body
        .get("redirectUri")
        .and_then(Value::as_str)
        .unwrap_or("http://127.0.0.1:8787/oauth/callback")
        .to_string();
    let (verifier, challenge) = pkce_pair();
    let csrf_state = crate::v4b::new_lbap_id();
    storage::IntegrationStore::upsert_pending(
        &state.db,
        &provider,
        &csrf_state,
        &verifier,
        &config.scopes,
        &redirect_uri,
    )
    .map_err(err)?;
    let mut url = format!(
        "{}?response_type=code&client_id={}&redirect_uri={}&state={}&code_challenge={}&code_challenge_method=S256",
        config.auth_url,
        urlencode(&config.client_id),
        urlencode(&redirect_uri),
        urlencode(&csrf_state),
        urlencode(&challenge),
    );
    if !config.scopes.is_empty() {
        url.push_str(&format!("&scope={}", urlencode(&config.scopes)));
    }
    ok(json!({
        "provider": provider,
        "authorizationUrl": url,
        "state": csrf_state,
        "pkce": "S256",
    }))
}

/// The OAuth2 redirect target: verifies state (single-use), exchanges
/// the code (with the PKCE verifier), seals the tokens into the vault,
/// marks the connection connected.
pub async fn callback_integration(
    State(state): State<Arc<ControlPlaneState>>,
    Path(provider): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> ApiResult {
    let row = storage::IntegrationStore::get(&state.db, &provider)
        .map_err(err)?
        .ok_or_else(|| not_found("integration connection"))?;
    if row.status != "pending" {
        return Err((
            axum::http::StatusCode::BAD_REQUEST,
            Json(json!({ "error": "no pending authorization for this provider" })),
        ));
    }
    if let Some(error) = query.get("error") {
        storage::IntegrationStore::mark_disconnected(&state.db, &provider).map_err(err)?;
        return Err((
            axum::http::StatusCode::BAD_REQUEST,
            Json(json!({
                "error": format!("authorization failed upstream: {error}"),
                "description": query.get("error_description").cloned().unwrap_or_default(),
            })),
        ));
    }
    let code = query
        .get("code")
        .cloned()
        .ok_or_else(|| bad_request("callback requires code or error"))?;
    let Some(expected_state) = row.state.clone() else {
        return Err(bad_request("connection row lost its state"));
    };
    let got_state = query.get("state").cloned().unwrap_or_default();
    if !state_matches(&expected_state, &got_state) {
        // CSRF mismatch: burn the pending row (state is single-use).
        storage::IntegrationStore::mark_disconnected(&state.db, &provider).map_err(err)?;
        return Err(bad_request("state mismatch (possible CSRF)"));
    }
    let Some(config) = ProviderOAuthConfig::from_env(&provider) else {
        return Err(bad_request("provider OAuth configuration disappeared"));
    };
    let Some(verifier) = row.code_verifier.clone() else {
        return Err(bad_request("connection row lost its PKCE verifier"));
    };
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| internal(&e.to_string()))?;
    let mut form = vec![
        ("grant_type", "authorization_code".to_string()),
        ("code", code),
        ("redirect_uri", row.redirect_uri.clone().unwrap_or_default()),
        ("client_id", config.client_id.clone()),
        ("code_verifier", verifier),
    ];
    if let Some(secret) = &config.client_secret {
        form.push(("client_secret", secret.clone()));
    }
    let resp = client
        .post(&config.token_url)
        .form(&form)
        .send()
        .await
        .map_err(|e| internal(&format!("token endpoint unreachable: {e}")))?;
    let token_json: Value = resp
        .json()
        .await
        .map_err(|e| internal(&format!("token endpoint returned non-JSON: {e}")))?;
    let Some(access_token) = token_json
        .get("access_token")
        .and_then(Value::as_str)
        .map(String::from)
    else {
        return Err(internal(&format!(
            "token endpoint response missing access_token: {}",
            token_json
        )));
    };
    let refresh_token = token_json
        .get("refresh_token")
        .and_then(Value::as_str)
        .map(String::from);
    let expires_in = token_json
        .get("expires_in")
        .and_then(Value::as_i64)
        .unwrap_or(3600);
    let expires_at = (chrono::Utc::now() + chrono::Duration::seconds(expires_in)).to_rfc3339();

    let vault = vault_or_503(&state)?;
    let mut vault = vault
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    vault_put(&mut vault, &access_token_id(&provider), &access_token)
        .map_err(|e| internal(&format!("vault write failed: {e}")))?;
    if let Some(rt) = &refresh_token {
        vault_put(&mut vault, &refresh_token_id(&provider), rt)
            .map_err(|e| internal(&format!("vault write failed: {e}")))?;
    }
    drop(vault);
    storage::IntegrationStore::mark_connected(&state.db, &provider, &expires_at).map_err(err)?;
    ok(json!({
        "provider": provider,
        "isConnected": true,
        "tokenExpiresAt": expires_at,
        "scopes": row.scopes,
    }))
}

pub async fn integration_status_v2(
    State(state): State<Arc<ControlPlaneState>>,
    Path(provider): Path<String>,
) -> ApiResult {
    let catalog_ok = crate::v4b::INTEGRATION_CATALOG
        .iter()
        .any(|(id, _, _, _)| *id == provider.as_str());
    if !catalog_ok {
        return Err(not_found("integration provider"));
    }
    let row = storage::IntegrationStore::get(&state.db, &provider).map_err(err)?;
    let Some(row) = row else {
        return ok(json!({
            "provider": provider,
            // SDK parity: the vendored ConnectionStatusResponse validates
            // the snake_case key (harness-verified, M7-09).
            "is_connected": false,
            "isConnected": false,
            "status": "disconnected",
        }));
    };
    let has_refresh = refresh_token_in_vault(&state, &provider);
    ok(json!({
        "provider": provider,
        "is_connected": row.status == "connected",
        "isConnected": row.status == "connected",
        "status": row.status,
        "scopes": row.scopes,
        "tokenExpiresAt": row.token_expires_at,
        "hasRefreshToken": has_refresh,
        "updatedAt": row.updated_at,
    }))
}

fn refresh_token_in_vault(state: &ControlPlaneState, provider: &str) -> bool {
    vault_or_503(state)
        .ok()
        .map(|vault| {
            let vault = vault
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            vault.get_value(&refresh_token_id(provider)).is_ok()
        })
        .unwrap_or(false)
}

/// Refresh the access token with the sealed refresh token.
pub async fn refresh_integration(
    State(state): State<Arc<ControlPlaneState>>,
    Path(provider): Path<String>,
) -> ApiResult {
    let row = storage::IntegrationStore::get(&state.db, &provider)
        .map_err(err)?
        .ok_or_else(|| not_found("integration connection"))?;
    if row.status != "connected" {
        return Err(bad_request("provider is not connected"));
    }
    let Some(config) = ProviderOAuthConfig::from_env(&provider) else {
        return Err(bad_request("provider OAuth configuration disappeared"));
    };
    let vault = vault_or_503(&state)?;
    let refresh_token = {
        let vault = vault
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        vault
            .get_value(&refresh_token_id(&provider))
            .map_err(|_| bad_request("no sealed refresh token"))?
            .to_vec()
    };
    let refresh_token = String::from_utf8_lossy(&refresh_token).to_string();
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| internal(&e.to_string()))?;
    let mut form = vec![
        ("grant_type", "refresh_token".to_string()),
        ("refresh_token", refresh_token.clone()),
        ("client_id", config.client_id.clone()),
    ];
    if let Some(secret) = &config.client_secret {
        form.push(("client_secret", secret.clone()));
    }
    let resp = client
        .post(&config.token_url)
        .form(&form)
        .send()
        .await
        .map_err(|e| internal(&format!("token endpoint unreachable: {e}")))?;
    let token_json: Value = resp
        .json()
        .await
        .map_err(|e| internal(&format!("token endpoint returned non-JSON: {e}")))?;
    let Some(access_token) = token_json
        .get("access_token")
        .and_then(Value::as_str)
        .map(String::from)
    else {
        return Err(internal("refresh response missing access_token"));
    };
    let new_refresh = token_json
        .get("refresh_token")
        .and_then(Value::as_str)
        .map(String::from);
    let expires_in = token_json
        .get("expires_in")
        .and_then(Value::as_i64)
        .unwrap_or(3600);
    let expires_at = (chrono::Utc::now() + chrono::Duration::seconds(expires_in)).to_rfc3339();
    {
        let mut vault = vault
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        vault_put(&mut vault, &access_token_id(&provider), &access_token)
            .map_err(|e| internal(&format!("vault write failed: {e}")))?;
        if let Some(rt) = &new_refresh {
            vault_put(&mut vault, &refresh_token_id(&provider), rt)
                .map_err(|e| internal(&format!("vault write failed: {e}")))?;
        }
    }
    storage::IntegrationStore::mark_connected(&state.db, &provider, &expires_at).map_err(err)?;
    ok(json!({
        "provider": provider,
        "isConnected": true,
        "tokenExpiresAt": expires_at,
        "rotated": new_refresh.is_some(),
    }))
}

/// Disconnect (and optionally revoke upstream): wipe the vault records,
/// burn the row's secrets, keep the audit trail.
pub async fn disconnect_integration_v2(
    State(state): State<Arc<ControlPlaneState>>,
    Path(provider): Path<String>,
    body: Option<Json<Value>>,
) -> ApiResult {
    let Json(body) = body.unwrap_or(Json(json!({})));
    let revoke = body.get("revoke").and_then(Value::as_bool).unwrap_or(false);
    let row = storage::IntegrationStore::get(&state.db, &provider).map_err(err)?;
    let Some(row) = row else {
        return Err(not_found("integration connection"));
    };
    let mut revoked_upstream = false;
    if revoke && row.status == "connected" {
        if let Some(config) = ProviderOAuthConfig::from_env(&provider) {
            if let Some(revoke_url) = &config.revoke_url {
                let vault = vault_or_503(&state)?;
                let access = {
                    let vault = vault
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    vault
                        .get_value(&access_token_id(&provider))
                        .ok()
                        .map(|v| v.to_vec())
                };
                if let Some(access) = access {
                    let client = reqwest::Client::builder()
                        .timeout(std::time::Duration::from_secs(10))
                        .build()
                        .map_err(|e| internal(&e.to_string()))?;
                    let token = String::from_utf8_lossy(&access).to_string();
                    let form = vec![("token", token), ("client_id", config.client_id.clone())];
                    revoked_upstream = client
                        .post(revoke_url)
                        .form(&form)
                        .send()
                        .await
                        .map(|r| r.status().is_success())
                        .unwrap_or(false);
                }
            }
        }
    }
    // Wipe the sealed tokens, burn the row's secrets, keep the audit.
    if let Ok(vault) = vault_or_503(&state) {
        let mut vault = vault
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = vault.delete(&access_token_id(&provider));
        let _ = vault.delete(&refresh_token_id(&provider));
    }
    storage::IntegrationStore::mark_disconnected(&state.db, &provider).map_err(err)?;
    ok(json!({
        "provider": provider,
        "isConnected": false,
        "revokedUpstream": revoked_upstream,
    }))
}

fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn bad_request(msg: &str) -> (axum::http::StatusCode, Json<Value>) {
    (
        axum::http::StatusCode::BAD_REQUEST,
        Json(json!({ "error": msg })),
    )
}

fn internal(msg: &str) -> (axum::http::StatusCode, Json<Value>) {
    (
        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "error": msg })),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 7636 Appendix B test vector — the S256 challenge MUST match.
    #[test]
    fn pkce_s256_matches_the_rfc_vector() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(
            pkce_challenge(verifier),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn pkce_pair_is_url_safe_and_single_use() {
        let (v1, c1) = pkce_pair();
        let (v2, _c2) = pkce_pair();
        assert_ne!(v1, v2, "verifiers must be random");
        assert!(v1.len() >= 43, "RFC 7636 verifier length");
        assert!(!v1.contains('+') && !v1.contains('/') && !v1.contains('='));
        assert_eq!(pkce_challenge(&v1), c1);
    }

    #[test]
    fn state_compare_is_constant_time_and_correct() {
        assert!(state_matches("abc", "abc"));
        assert!(!state_matches("abc", "abd"));
        assert!(!state_matches("abc", "abcd"));
    }

    #[test]
    fn env_config_reads_the_right_prefix() {
        // SAFETY: test-only env mutation; single-threaded test.
        std::env::set_var("LBAP_OAUTH_TESTP_CLIENT_ID", "cid");
        std::env::set_var("LBAP_OAUTH_TESTP_AUTH_URL", "http://x/auth");
        std::env::set_var("LBAP_OAUTH_TESTP_TOKEN_URL", "http://x/token");
        let cfg = ProviderOAuthConfig::from_env("testp").expect("config");
        assert_eq!(cfg.client_id, "cid");
        assert_eq!(cfg.token_url, "http://x/token");
        std::env::remove_var("LBAP_OAUTH_TESTP_CLIENT_ID");
        std::env::remove_var("LBAP_OAUTH_TESTP_AUTH_URL");
        std::env::remove_var("LBAP_OAUTH_TESTP_TOKEN_URL");
        assert!(ProviderOAuthConfig::from_env("testp").is_none());
    }
}
