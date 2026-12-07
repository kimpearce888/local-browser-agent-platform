//! M4-03d OIDC+PKCE e2e (ADR-043 §4): a REAL IdP runs on a loopback
//! TCP listener (its own thread + runtime) minting REAL ed25519-signed
//! id_tokens (EdDSA, kid-tagged) and serving a REAL JWKS endpoint; the
//! client (this crate) completes the full Authorization-Code +
//! PKCE(S256) flow with genuine signature verification. Negative cases
//! ride the same wire: wrong state, wrong verifier, tampered token,
//! expired token, unknown issuer.

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::Router;
use ed25519_compact::KeyPair;
use iam::{
    authorize_url, exchange_code, login_with_oidc, verify_id_token, OidcConfig, PkceChallenge,
};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

const KID: &str = "test-ed-key";
const AUDIENCE: &str = "lbap-client";
const CLIENT_SECRET: &str = "client-secret-from-vault";

/// Ed25519 PKCS8 v2 DER = fixed prefix + raw 32-byte seed (the exact
/// structure jsonwebtoken's `EncodingKey::from_ed_der` expects).
fn ed25519_pkcs8(seed: &[u8; 32]) -> Vec<u8> {
    let mut der = Vec::with_capacity(48);
    der.extend_from_slice(&[
        0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04,
        0x20,
    ]);
    der.extend_from_slice(seed);
    der
}

fn b64url(data: &[u8]) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(CHARS[(n >> 18) as usize & 63] as char);
        out.push(CHARS[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(CHARS[(n >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(CHARS[n as usize & 63] as char);
        }
    }
    out
}

fn parse_form(body: &str) -> HashMap<String, String> {
    body.split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn now_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_secs() as i64
}

#[derive(Clone)]
struct IdpState {
    keys: Arc<EncodingKey>,
    public_x: Arc<String>,
    base: Arc<String>,
    /// authorization_code -> (code_challenge, redirect_uri)
    codes: Arc<Mutex<HashMap<String, (String, String)>>>,
    /// When true, minted tokens carry an exp in the past.
    expire_tokens: Arc<Mutex<bool>>,
}

async fn authorize(
    State(state): State<IdpState>,
    Query(p): Query<HashMap<String, String>>,
) -> axum::response::Response {
    if p.get("client_id").map(String::as_str) != Some(AUDIENCE) {
        return axum::response::Response::builder()
            .status(StatusCode::BAD_REQUEST)
            .body(axum::body::Body::from("bad client_id"))
            .expect("response");
    }
    if p.get("code_challenge_method").map(String::as_str) != Some("S256") {
        return axum::response::Response::builder()
            .status(StatusCode::BAD_REQUEST)
            .body(axum::body::Body::from("PKCE S256 required"))
            .expect("response");
    }
    let code = format!("auth-code-{}", now_s());
    state.codes.lock().unwrap().insert(
        code.clone(),
        (
            p.get("code_challenge").cloned().unwrap_or_default(),
            p.get("redirect_uri").cloned().unwrap_or_default(),
        ),
    );
    let target = format!(
        "/captured?code={code}&state={}",
        p.get("state").cloned().unwrap_or_default()
    );
    // REAL redirect: the Location header is what a browser follows.
    axum::response::Response::builder()
        .status(StatusCode::FOUND)
        .header("Location", target)
        .body(axum::body::Body::empty())
        .expect("redirect response")
}

async fn token(State(state): State<IdpState>, body: String) -> impl IntoResponse {
    let p = parse_form(&body);
    if p.get("grant_type").map(String::as_str) != Some("authorization_code") {
        return (StatusCode::BAD_REQUEST, "grant_type".to_string());
    }
    if p.get("client_id").map(String::as_str) != Some(AUDIENCE)
        || p.get("client_secret").map(String::as_str) != Some(CLIENT_SECRET)
    {
        return (StatusCode::UNAUTHORIZED, "client auth".to_string());
    }
    let mut codes = state.codes.lock().unwrap();
    let Some((challenge, _redirect)) = codes
        .get(p.get("code").map(String::as_str).unwrap_or(""))
        .cloned()
    else {
        return (StatusCode::BAD_REQUEST, "unknown code".to_string());
    };
    // RFC 7636 §4.6: the IdP recomputes S256(verifier) and compares.
    let verifier = p.get("code_verifier").cloned().unwrap_or_default();
    if !PkceChallenge::verify_pair(&verifier, &challenge) {
        return (
            StatusCode::BAD_REQUEST,
            "PKCE verification failed".to_string(),
        );
    }
    let exp = if *state.expire_tokens.lock().unwrap() {
        now_s() - 10
    } else {
        now_s() + 300
    };
    let claims = serde_json::json!({
        "iss": *state.base,
        "sub": "user-sub-42",
        "aud": AUDIENCE,
        "exp": exp,
        "iat": now_s(),
        "email": "sso.user@example.com",
        "name": "SSO User",
    });
    let mut header = Header::new(Algorithm::EdDSA);
    header.kid = Some(KID.to_string());
    let id_token = jsonwebtoken::encode(&header, &claims, &state.keys).expect("sign");
    // The code is single-use.
    codes.remove(p.get("code").map(String::as_str).unwrap_or(""));
    (
        StatusCode::OK,
        serde_json::json!({
            "access_token": "at-irrelevant-for-login",
            "id_token": id_token,
            "token_type": "Bearer",
        })
        .to_string(),
    )
}

async fn jwks(State(state): State<IdpState>) -> impl IntoResponse {
    let json = serde_json::json!({
        "keys": [{
            "kty": "OKP",
            "crv": "Ed25519",
            "alg": "EdDSA",
            "kid": KID,
            "x": *state.public_x,
        }]
    });
    (StatusCode::OK, json.to_string())
}

/// Boot the IdP on 127.0.0.1:0 in its own runtime thread; return the
/// base URL and a shared state handle (for the expiry switch).
fn spawn_idp() -> (String, IdpState) {
    let kp = KeyPair::generate();
    let seed: [u8; 32] = kp.sk[..32].try_into().expect("seed");
    let public: [u8; 32] = kp.pk[..32].try_into().expect("pk");
    let (tx, rx) = std::sync::mpsc::channel();
    // The FULL state (with the real base URL as issuer) is built
    // INSIDE the server thread after binding, and shipped back through
    // the channel — the issuer in minted tokens and the issuer the
    // client verifies against are then the same string by construction.
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("idp runtime");
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind");
            let port = listener.local_addr().expect("addr").port();
            let base = format!("http://127.0.0.1:{port}");
            let state = IdpState {
                keys: Arc::new(EncodingKey::from_ed_der(&ed25519_pkcs8(&seed))),
                public_x: Arc::new(b64url(&public)),
                base: Arc::new(base.clone()),
                codes: Arc::new(Mutex::new(HashMap::new())),
                expire_tokens: Arc::new(Mutex::new(false)),
            };
            let app = Router::new()
                .route("/authorize", get(authorize))
                .route("/token", post(token))
                .route("/.well-known/jwks.json", get(jwks))
                .with_state(state.clone());
            let _ = tx.send((base, state));
            let _ = axum::serve(listener, app).await;
        });
    });
    rx.recv().expect("idp bound")
}

fn client_config(base: &str) -> OidcConfig {
    iam::oidc::init_jwt_crypto();
    OidcConfig {
        issuer: base.to_string(),
        client_id: AUDIENCE.to_string(),
        client_secret: CLIENT_SECRET.to_string(),
        redirect_uri: "http://127.0.0.1:9999/callback".to_string(),
        jwks_url: format!("{base}/.well-known/jwks.json"),
    }
}

/// Walk the authorize leg over REAL HTTP (redirect NOT followed — the
/// test acts as the browser) and extract code+state from Location.
fn authorize_leg(config: &OidcConfig, pkce: &PkceChallenge) -> (String, String) {
    let url = authorize_url(config, pkce);
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client");
    let resp = client.get(&url).send().expect("authorize call");
    assert_eq!(resp.status(), reqwest::StatusCode::FOUND, "302 expected");
    let location = resp
        .headers()
        .get("location")
        .expect("Location header")
        .to_str()
        .expect("ascii")
        .to_string();
    let query = location.split('?').nth(1).unwrap_or("");
    let parts = parse_form(query);
    let code = parts.get("code").cloned().unwrap_or_default();
    let state = parts.get("state").cloned().unwrap_or_default();
    assert!(!code.is_empty(), "IdP issued a code");
    (code, state)
}

#[test]
fn full_oidc_pkce_login_provisions_and_rebinds() {
    let (base, _state) = spawn_idp();
    let config = client_config(&base);
    let db = storage::Db::open_in_memory().expect("db");

    let pkce = PkceChallenge::new();
    let (code, returned_state) = authorize_leg(&config, &pkce);
    assert_eq!(returned_state, pkce.state, "state survives the browser leg");

    // PKCE algebra sanity (RFC 7636 §4.2 definition, exercised for real
    // by the IdP's rejection path below).
    assert!(PkceChallenge::verify_pair(
        &pkce.verifier,
        &pkce.challenge_s256
    ));
    assert!(!PkceChallenge::verify_pair(
        "wrong-verifier",
        &pkce.challenge_s256
    ));

    // FIRST login: provisions the user (OIDC-only — no password).
    let (user, provisioned) =
        login_with_oidc(&db, &config, &code, &pkce, &returned_state).expect("login");
    assert!(provisioned, "new email provisions");
    assert_eq!(user.email, "sso.user@example.com");
    assert!(
        user.password_hash.is_none(),
        "OIDC-only user has NO password"
    );
    // The login audited itself (auth.oidc_provision).
    let audit = storage::iam::IamStore::export_audit(&db).expect("export");
    assert!(
        audit.iter().any(|r| r.action == "auth.oidc_provision"),
        "{audit:?}"
    );
    storage::iam::IamStore::verify_audit_chain(&db).expect("chain ok");

    // SECOND login with a fresh attempt: same identity, no duplicate row.
    let pkce2 = PkceChallenge::new();
    let (code2, state2) = authorize_leg(&config, &pkce2);
    let (user2, provisioned2) =
        login_with_oidc(&db, &config, &code2, &pkce2, &state2).expect("re-login");
    assert!(!provisioned2, "existing email rebinds");
    assert_eq!(user2.id, user.id);
}

#[test]
fn state_mismatch_pkce_reject_and_tampered_token_fail_on_the_wire() {
    let (base, _state) = spawn_idp();
    let config = client_config(&base);
    let db = storage::Db::open_in_memory().expect("db");

    // CSRF defense: a forged/rotated state aborts BEFORE any network
    // call is even needed for the token (client-side check first).
    let pkce = PkceChallenge::new();
    let (code, _state_ret) = authorize_leg(&config, &pkce);
    let forged = login_with_oidc(&db, &config, &code, &pkce, "attacker-state");
    assert!(
        matches!(forged, Err(iam::OidcError::StateMismatch)),
        "state mismatch must abort: {forged:?}"
    );

    // PKCE enforced by the IdP: a stolen authorization code is useless
    // without the verifier (this is THE code-interception defense).
    let pkce2 = PkceChallenge::new();
    let (code2, _s) = authorize_leg(&config, &pkce2);
    let wrong_verifier = PkceChallenge::new(); // different verifier
    let rejected = exchange_code(&config, &code2, &wrong_verifier);
    assert!(
        matches!(rejected, Err(iam::OidcError::TokenEndpoint(400))),
        "IdP must reject the wrong verifier: {rejected:?}"
    );

    // Tampered id_token: flip a payload character — signature fails.
    let pkce3 = PkceChallenge::new();
    let (code3, _s3) = authorize_leg(&config, &pkce3);
    let tokens = exchange_code(&config, &code3, &pkce3).expect("exchange");
    let mut parts: Vec<&str> = tokens.id_token.split('.').collect();
    let payload = parts[1].to_string();
    let flipped = payload
        .strip_prefix('e')
        .map(|rest| format!("f{rest}"))
        .unwrap_or_else(|| format!("e{payload}"));
    parts[1] = Box::leak(flipped.into_boxed_str());
    let tampered: &'static str = Box::leak(parts.join(".").into_boxed_str());
    let tampered_result = verify_id_token(tampered, &config.jwks_url, &base, AUDIENCE);
    assert!(
        matches!(tampered_result, Err(iam::OidcError::IdToken(_))),
        "tampered token must fail signature verification: {tampered_result:?}"
    );

    // Unknown issuer (phishing IdP config) fails claims verification.
    assert!(matches!(
        verify_id_token(
            &tokens.id_token,
            &config.jwks_url,
            "https://phisher.test",
            AUDIENCE
        ),
        Err(iam::OidcError::IdToken(_))
    ));
}

#[test]
fn expired_id_token_is_refused_immediately() {
    let (base, state) = spawn_idp();
    let config = client_config(&base);
    *state.expire_tokens.lock().unwrap() = true;
    let pkce = PkceChallenge::new();
    let (code, _s) = authorize_leg(&config, &pkce);
    let tokens = exchange_code(&config, &code, &pkce).expect("exchange succeeds");
    // leeway=0: an expired token fails, no clock slop forgiveness.
    let refused = verify_id_token(&tokens.id_token, &config.jwks_url, &base, AUDIENCE);
    let refused_msg = match &refused {
        Err(iam::OidcError::IdToken(msg)) => msg.clone(),
        other => panic!("expired token must be refused by claims validation: {other:?}"),
    };
    assert!(
        refused_msg.contains("expired")
            || refused_msg.contains("Exp")
            || refused_msg.contains("exp"),
        "expiration must be the reason: {refused_msg}"
    );
}
