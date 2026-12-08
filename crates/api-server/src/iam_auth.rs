//! M5-01 (ADR-047): IAM REST auth layer — the ADR-043 deferral paid.
//!
//! ONE middleware over the whole control-plane router:
//! - `LBAP_IAM_REQUIRED=1` → every non-public route needs
//!   `Authorization: Bearer lbap_<...>` whose token passes
//!   [`storage::iam::IamStore::authorize_api_token`] for the route's
//!   required scope (revocation/expiry/owner-disabled all enforced
//!   inside the store — ADR-043).
//! - The `/api/v1/iam/*` management surface is ALWAYS enforced (even
//!   with the flag off) and additionally requires
//!   `platform_admin == true` on the token's user row.
//! - Every authorize — allowed or refused — is written to the
//!   hash-chained audit log, so the chain proves what the API served
//!   AND what it refused.
//!
//! Bearer tokens are the ONLY credential on this surface (ADR-047
//! §4): cookie/OIDC session middleware for browser-origin UI auth is
//! a future ADR (ADR-043), not this layer.

use axum::extract::{FromRequest, State};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;
use std::sync::Arc;

use crate::queries::ControlPlaneState;
use storage::iam::{
    ApiTokenRow, IamError, IamStore, UserRow, EMAIL_VERIFY_LIMIT, PASSWORD_RESET_LIMIT,
    PUBLIC_WINDOW_MS,
};

/// A request's resolved identity, inserted as a request extension for
/// downstream handlers (e.g. `/api/v1/iam/me`).
#[derive(Clone, Debug)]
pub struct AuthedRequest {
    pub token: ApiTokenRow,
    pub user: UserRow,
}

/// Public routes: no credential, in either mode. ADR-050 adds the
/// two token-consumption endpoints — the caller of a password reset
/// is locked out by definition, and email verification happens before
/// any credential exists for the address. Both are rate-limited and
/// audited in their handlers.
fn is_public(path: &str) -> bool {
    path == "/healthz"
        || path == "/api/v1/meta"
        || path == "/api/v1/iam/password-reset"
        || path == "/api/v1/iam/email-verify"
}

/// The management surface: ALWAYS enforced, admin-only — EXCEPT
/// `/api/v1/iam/me`, the self-service whoami (ADR-047 §3): it falls
/// through to the generic fail-closed family scope (`api:read`), the
/// minting convention every client token carries.
fn is_admin_surface(path: &str) -> bool {
    if path == "/api/v1/iam/me" {
        return false;
    }
    path.starts_with("/api/v1/iam/")
}

/// Route-family scope map (ADR-047 §2). Path prefixes map to scope
/// families; write methods demand `:write`, reads `:read`. Unknown
/// API paths fail CLOSED (generic `api` scope) so an unmapped route
/// can never silently skip the gate.
pub fn required_scope(method: &Method, path: &str) -> Option<String> {
    if is_public(path) {
        return None;
    }
    // ADR-050: the self-service password change is the caller's OWN
    // credential operation — api:write, not iam:admin.
    if path == "/api/v1/iam/password" {
        return Some("api:write".to_string());
    }
    if is_admin_surface(path) {
        return Some("iam:admin".to_string());
    }
    const FAMILIES: &[&str] = &[
        "runs",
        "sessions",
        "browsers",
        "profiles",
        "secrets",
        "skills",
        "agents",
        "workflows",
        "schedules",
        "teams",
        "executions",
        "approvals",
        "workspaces",
        "diagnostics",
        "models",
        "viewer",
        "hooks",
        "feedback",
        "wallet",
        "scheduler",
        "zdr",
    ];
    let write = matches!(
        *method,
        Method::POST | Method::PUT | Method::DELETE | Method::PATCH
    );
    for family in FAMILIES {
        if path.contains(&format!("/api/v1/{family}"))
            || path.contains(&format!("/api/v4/{family}"))
        {
            let suffix = if write { "write" } else { "read" };
            return Some(format!("{family}:{suffix}"));
        }
    }
    let suffix = if write { "write" } else { "read" };
    Some(format!("api:{suffix}"))
}

/// The middleware. Mounted once over the merged control-plane router.
pub async fn authorize(
    State(state): State<Arc<ControlPlaneState>>,
    req: axum::extract::Request,
    next: Next,
) -> Response {
    let path = req.uri().path().to_string();
    let method = req.method().clone();
    let Some(needed) = required_scope(&method, &path) else {
        return next.run(req).await;
    };

    let admin_surface = is_admin_surface(&path);
    let enforcement_on = state.iam_required || admin_surface;
    if !enforcement_on {
        return next.run(req).await;
    }

    let outcome = check(&state, &req, &needed, admin_surface);
    let (status, body, token_id, user_id) = match &outcome {
        Ok(authed) => (
            StatusCode::OK,
            json!({"allowed": true, "scopes": authed.token.scopes}),
            Some(authed.token.id.clone()),
            Some(authed.user.id.clone()),
        ),
        Err((status, reason, detail)) => (
            *status,
            json!({"allowed": false, "reason": reason, "needed_scope": needed, "detail": detail}),
            None,
            None,
        ),
    };
    // Audit EVERY decision (ADR-047 §2): allowed and refused alike.
    let _ = IamStore::audit(
        &state.db,
        user_id.as_deref(),
        token_id.as_deref(),
        "iam.authorize",
        &path,
        &json!({"method": method.as_str(), "allowed": status.is_success(), "outcome": body})
            .to_string(),
    );
    if let Ok(authed) = outcome {
        let mut req = req;
        req.extensions_mut().insert(AuthedRequest {
            token: authed.token,
            user: authed.user,
        });
        return next.run(req).await;
    }
    let (status, reason, detail) = outcome.err().unwrap();
    // The response body carries the SAME typed reason the audit row
    // stores — what the client saw is what the audit proves.
    (
        status,
        Json(json!({
            "allowed": false,
            "reason": reason,
            "needed_scope": needed,
            "detail": detail,
        })),
    )
        .into_response()
}

type AuthError = (StatusCode, &'static str, serde_json::Value);

fn check(
    state: &Arc<ControlPlaneState>,
    req: &axum::extract::Request,
    needed: &str,
    admin_surface: bool,
) -> Result<AuthedRequest, AuthError> {
    use storage::iam::IamError;
    let header = req
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let plaintext = header
        .strip_prefix("Bearer ")
        .filter(|t| t.starts_with("lbap_"))
        .ok_or_else(|| {
            (
                StatusCode::UNAUTHORIZED,
                "missing_token",
                json!({"hint": "Authorization: Bearer lbap_..."}),
            )
        })?;
    let token = match IamStore::authorize_api_token(&state.db, plaintext, needed) {
        Ok(t) => t,
        Err(IamError::TokenRejected(msg)) => {
            // The store (ADR-043) reports BOTH invalid-token and
            // scope-denial as TokenRejected; the scope-denial message
            // is a stable, storage-tested contract ("scope <s> not
            // granted"). Map it to 403; everything else is 401.
            if msg.contains("not granted") {
                return Err((
                    StatusCode::FORBIDDEN,
                    "scope_denied",
                    json!({"hint": "token lacks the required scope"}),
                ));
            }
            return Err((
                StatusCode::UNAUTHORIZED,
                "token_inactive",
                json!({"hint": "revoked, expired, unknown token, or inactive owner"}),
            ));
        }
        Err(_) => {
            return Err((
                StatusCode::UNAUTHORIZED,
                "token_invalid",
                json!({"hint": "revoked, expired, or unknown token"}),
            ));
        }
    };
    let user = IamStore::get_user(&state.db, &token.user_id)
        .ok()
        .flatten()
        .ok_or_else(|| {
            (
                StatusCode::UNAUTHORIZED,
                "token_invalid",
                json!({"hint": "owning user missing or disabled"}),
            )
        })?;
    if user.status != "active" {
        return Err((
            StatusCode::UNAUTHORIZED,
            "token_invalid",
            json!({"hint": "owning user is not active"}),
        ));
    }
    if admin_surface && !user.platform_admin {
        return Err((
            StatusCode::FORBIDDEN,
            "not_platform_admin",
            json!({"hint": "management surface needs a platform admin"}),
        ));
    }
    Ok(AuthedRequest { token, user })
}

// ------------------------------------------------------ management routes

/// POST /api/v1/iam/users — create a user (admin).
pub async fn create_user(
    State(state): State<Arc<ControlPlaneState>>,
    req: axum::extract::Request,
) -> Response {
    let body: serde_json::Value =
        match axum::Json::<serde_json::Value>::from_request(req, &()).await {
            Ok(axum::Json(v)) => v,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": e.to_string()})),
                )
                    .into_response();
            }
        };
    let Some(email) = body.get("email").and_then(|v| v.as_str()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "email required"})),
        )
            .into_response();
    };
    let display = body
        .get("display_name")
        .and_then(|v| v.as_str())
        .unwrap_or(email);
    let password = body.get("password").and_then(|v| v.as_str());
    let admin = body
        .get("platform_admin")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    match IamStore::create_user(&state.db, email, display, password, admin) {
        Ok(user) => (StatusCode::CREATED, Json(json!({"user": user}))).into_response(),
        Err(e) => (StatusCode::CONFLICT, Json(json!({"error": e.to_string()}))).into_response(),
    }
}

/// POST /api/v1/iam/tokens — mint a scoped token (admin). The
/// plaintext is returned ONCE, exactly like the CLI (ADR-043).
pub async fn mint_token(
    State(state): State<Arc<ControlPlaneState>>,
    req: axum::extract::Request,
) -> Response {
    let body: serde_json::Value =
        match axum::Json::<serde_json::Value>::from_request(req, &()).await {
            Ok(axum::Json(v)) => v,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": e.to_string()})),
                )
                    .into_response();
            }
        };
    let Some(user_id) = body.get("user_id").and_then(|v| v.as_str()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "user_id required"})),
        )
            .into_response();
    };
    let Some(name) = body.get("name").and_then(|v| v.as_str()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "name required"})),
        )
            .into_response();
    };
    let Some(scopes) = body.get("scopes").and_then(|v| v.as_array()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "scopes array required"})),
        )
            .into_response();
    };
    let scopes: Vec<String> = scopes
        .iter()
        .filter_map(|s| s.as_str().map(str::to_string))
        .collect();
    let ttl = body.get("ttl_ms").and_then(|v| v.as_i64());
    match IamStore::create_api_token(&state.db, user_id, name, &scopes, ttl) {
        Ok((row, plaintext)) => (
            StatusCode::CREATED,
            Json(json!({"token": row, "plaintext": plaintext})),
        )
            .into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

/// GET /api/v1/iam/me — whoami for any valid token.
pub async fn me(
    State(_state): State<Arc<ControlPlaneState>>,
    req: axum::extract::Request,
) -> Response {
    match req.extensions().get::<AuthedRequest>() {
        Some(authed) => Json(json!({
            "user": {
                "id": authed.user.id,
                "email": authed.user.email,
                "platform_admin": authed.user.platform_admin,
            },
            "token": {
                "id": authed.token.id,
                "name": authed.token.name,
                "scopes": authed.token.scopes,
            }
        }))
        .into_response(),
        None => (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "no identity"})),
        )
            .into_response(),
    }
}

/// POST /api/v1/iam/users/{id}/password-reset-token (admin, ADR-050
/// §1): mint a single-use reset token. The plaintext is returned ONCE
/// and delivered out-of-band (the enrollment-token contract — no
/// email infrastructure exists or is claimed).
pub async fn mint_password_reset_token(
    State(state): State<Arc<ControlPlaneState>>,
    axum::extract::Path(user_id): axum::extract::Path<String>,
    req: axum::extract::Request,
) -> Response {
    let ttl = match axum::Json::<serde_json::Value>::from_request(req, &()).await {
        Ok(axum::Json(v)) => v.get("ttl_ms").and_then(|x| x.as_i64()).unwrap_or(900_000),
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": e.to_string()})),
            )
                .into_response();
        }
    };
    if ttl <= 0 || ttl > 3_600_000 {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "ttl_ms must be in (0, 3600000]"})),
        )
            .into_response();
    }
    let _ = IamStore::audit(
        &state.db,
        None,
        None,
        "iam.password_reset.minted",
        &format!("user:{user_id}"),
        &json!({"ttl_ms": ttl}).to_string(),
    );
    // NOTE: the middleware's iam.authorize audit already recorded the
    // ACTOR for this admin call; the minted marker above is the
    // resource-side trail. The mint itself:
    match IamStore::mint_password_reset(&state.db, &user_id, ttl) {
        Ok(token) => (StatusCode::CREATED, Json(json!({"token": token}))).into_response(),
        Err(e) => error_response(&e),
    }
}

/// POST /api/v1/iam/password-reset (PUBLIC + rate-limited, ADR-050
/// §1): consume a single-use reset token, rotate the password, and
/// revoke every API token the user owns. Unknown/used/expired tokens
/// all answer the same generic 400 — no validity oracle.
pub async fn password_reset(
    State(state): State<Arc<ControlPlaneState>>,
    req: axum::extract::Request,
) -> Response {
    let body: serde_json::Value =
        match axum::Json::<serde_json::Value>::from_request(req, &()).await {
            Ok(axum::Json(v)) => v,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": e.to_string()})),
                )
                    .into_response();
            }
        };
    let Some(token) = body.get("token").and_then(|v| v.as_str()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "token required"})),
        )
            .into_response();
    };
    let Some(new_password) = body.get("new_password").and_then(|v| v.as_str()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "new_password required"})),
        )
            .into_response();
    };
    if let Err(e) = IamStore::rate_limit(
        &state.db,
        "password-reset",
        PASSWORD_RESET_LIMIT,
        PUBLIC_WINDOW_MS,
    ) {
        return error_response(&e);
    }
    match IamStore::consume_password_reset(&state.db, token, new_password) {
        Ok(email) => {
            let _ = IamStore::audit(
                &state.db,
                None,
                None,
                "iam.password_reset.consumed",
                &format!("user:{email}"),
                &json!({"via": "public-route"}).to_string(),
            );
            (StatusCode::OK, Json(json!({"email": email}))).into_response()
        }
        Err(e) => error_response(&e),
    }
}

/// POST /api/v1/iam/password (authenticated, api:write, ADR-050 §1):
/// self-service change WITH the old credential in hand.
pub async fn change_password(
    State(state): State<Arc<ControlPlaneState>>,
    req: axum::extract::Request,
) -> Response {
    let Some(authed) = req.extensions().get::<AuthedRequest>().cloned() else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "no identity"})),
        )
            .into_response();
    };
    let body: serde_json::Value =
        match axum::Json::<serde_json::Value>::from_request(req, &()).await {
            Ok(axum::Json(v)) => v,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": e.to_string()})),
                )
                    .into_response();
            }
        };
    let Some(old_password) = body.get("old_password").and_then(|v| v.as_str()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "old_password required"})),
        )
            .into_response();
    };
    let Some(new_password) = body.get("new_password").and_then(|v| v.as_str()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "new_password required"})),
        )
            .into_response();
    };
    match IamStore::change_password(&state.db, &authed.user.id, old_password, new_password) {
        Ok(()) => {
            let _ = IamStore::audit(
                &state.db,
                Some(&authed.user.id),
                Some(&authed.token.id),
                "iam.password.changed",
                &format!("user:{}", authed.user.id),
                "{}",
            );
            (StatusCode::OK, Json(json!({"changed": true}))).into_response()
        }
        Err(e) => error_response(&e),
    }
}

/// POST /api/v1/iam/users/{id}/email-verification-token (admin,
/// ADR-050 §2): flip the user to PENDING (email_verified = false) and
/// mint the single-use verification token.
pub async fn mint_email_verification_token(
    State(state): State<Arc<ControlPlaneState>>,
    axum::extract::Path(user_id): axum::extract::Path<String>,
    req: axum::extract::Request,
) -> Response {
    let ttl = match axum::Json::<serde_json::Value>::from_request(req, &()).await {
        Ok(axum::Json(v)) => v
            .get("ttl_ms")
            .and_then(|x| x.as_i64())
            .unwrap_or(3_600_000),
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": e.to_string()})),
            )
                .into_response();
        }
    };
    if ttl <= 0 || ttl > 86_400_000 {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "ttl_ms must be in (0, 86400000]"})),
        )
            .into_response();
    }
    match IamStore::mint_email_verification(&state.db, &user_id, ttl) {
        Ok(token) => {
            let _ = IamStore::audit(
                &state.db,
                None,
                None,
                "iam.email_verification.minted",
                &format!("user:{user_id}"),
                &json!({"ttl_ms": ttl}).to_string(),
            );
            (StatusCode::CREATED, Json(json!({"token": token}))).into_response()
        }
        Err(e) => error_response(&e),
    }
}

/// POST /api/v1/iam/email-verify (PUBLIC + rate-limited, ADR-050 §2):
/// consume the verification token; email_verified flips to true.
pub async fn email_verify(
    State(state): State<Arc<ControlPlaneState>>,
    req: axum::extract::Request,
) -> Response {
    let body: serde_json::Value =
        match axum::Json::<serde_json::Value>::from_request(req, &()).await {
            Ok(axum::Json(v)) => v,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": e.to_string()})),
                )
                    .into_response();
            }
        };
    let Some(token) = body.get("token").and_then(|v| v.as_str()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "token required"})),
        )
            .into_response();
    };
    if let Err(e) = IamStore::rate_limit(
        &state.db,
        "email-verify",
        EMAIL_VERIFY_LIMIT,
        PUBLIC_WINDOW_MS,
    ) {
        return error_response(&e);
    }
    match IamStore::consume_email_verification(&state.db, token) {
        Ok(email) => {
            let _ = IamStore::audit(
                &state.db,
                None,
                None,
                "iam.email_verification.consumed",
                &format!("user:{email}"),
                &json!({"via": "public-route"}).to_string(),
            );
            (
                StatusCode::OK,
                Json(json!({"email": email, "verified": true})),
            )
                .into_response()
        }
        Err(e) => error_response(&e),
    }
}

/// Honest status mapping (ADR-050 §4): rate limited -> 429; rejected
/// tokens -> 400 generic; unknown user -> 404; auth failures -> 401;
/// the rest -> 500.
fn error_response(e: &IamError) -> Response {
    let (status, body): (StatusCode, serde_json::Value) = match e {
        IamError::RateLimited(_) => (
            StatusCode::TOO_MANY_REQUESTS,
            json!({"error": "rate limit exceeded", "retry_after_ms": PUBLIC_WINDOW_MS}),
        ),
        IamError::TokenRejected(_) => (StatusCode::BAD_REQUEST, json!({"error": "token rejected"})),
        IamError::UnknownUser(_) => (StatusCode::NOT_FOUND, json!({"error": "unknown user"})),
        IamError::AuthFailed(_) => (
            StatusCode::UNAUTHORIZED,
            json!({"error": "authentication failed"}),
        ),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": "internal error"}),
        ),
    };
    (status, Json(body)).into_response()
}

/// GET /api/v1/iam/audit/verify — chain integrity over HTTP (admin).
pub async fn audit_verify(State(state): State<Arc<ControlPlaneState>>) -> Response {
    match IamStore::verify_audit_chain(&state.db) {
        Ok(head) => Json(json!({"ok": true, "audit_chain_head": head})).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"ok": false, "error": e.to_string()})),
        )
            .into_response(),
    }
}

/// The management router. Merged into the control-plane trunk BEFORE
/// the auth middleware layer, so every route is covered by the gate.
pub fn management_router() -> axum::Router<Arc<ControlPlaneState>> {
    axum::Router::new()
        .route("/api/v1/iam/users", axum::routing::post(create_user))
        .route(
            "/api/v1/iam/users/{id}/password-reset-token",
            axum::routing::post(mint_password_reset_token),
        )
        .route(
            "/api/v1/iam/password-reset",
            axum::routing::post(password_reset),
        )
        .route("/api/v1/iam/password", axum::routing::post(change_password))
        .route(
            "/api/v1/iam/users/{id}/email-verification-token",
            axum::routing::post(mint_email_verification_token),
        )
        .route(
            "/api/v1/iam/email-verify",
            axum::routing::post(email_verify),
        )
        .route("/api/v1/iam/tokens", axum::routing::post(mint_token))
        .route("/api/v1/iam/me", axum::routing::get(me))
        .route("/api/v1/iam/audit/verify", axum::routing::get(audit_verify))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_routes_are_exempt() {
        assert!(required_scope(&Method::GET, "/healthz").is_none());
        assert!(required_scope(&Method::GET, "/api/v1/meta").is_none());
    }

    #[test]
    fn families_map_by_method() {
        assert_eq!(
            required_scope(&Method::GET, "/api/v1/runs").as_deref(),
            Some("runs:read")
        );
        assert_eq!(
            required_scope(&Method::POST, "/api/v4/runs").as_deref(),
            Some("runs:write")
        );
        assert_eq!(
            required_scope(&Method::DELETE, "/api/v1/secrets/x").as_deref(),
            Some("secrets:write")
        );
    }

    #[test]
    fn admin_surface_is_always_admin_scope() {
        assert_eq!(
            required_scope(&Method::POST, "/api/v1/iam/tokens").as_deref(),
            Some("iam:admin")
        );
    }

    #[test]
    fn me_uses_the_generic_fail_closed_family() {
        // /api/v1/iam/me is the self-service whoami: generic
        // fail-closed family scope (api:read), NOT iam:admin —
        // every client token carries api:read (ADR-047 3).
        assert_eq!(
            required_scope(&Method::GET, "/api/v1/iam/me").as_deref(),
            Some("api:read")
        );
    }

    #[test]
    fn unknown_api_paths_fail_closed() {
        assert_eq!(
            required_scope(&Method::GET, "/api/v1/something-new").as_deref(),
            Some("api:read")
        );
        assert_eq!(
            required_scope(&Method::POST, "/api/v4/brand-new").as_deref(),
            Some("api:write")
        );
    }
}
