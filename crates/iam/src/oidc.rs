//! OIDC Authorization-Code + PKCE S256 client with REAL id_token
//! verification (signature via JWKS, issuer/audience/exp claims).

use jsonwebtoken::jwk::{Jwk, JwkSet};
use jsonwebtoken::{decode, DecodingKey, Validation};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;

use storage::iam::{IamError, IamStore};
use storage::Db;

#[derive(Debug, thiserror::Error)]
pub enum OidcError {
    #[error("transport: {0}")]
    Transport(String),
    #[error("token endpoint returned status {0}")]
    TokenEndpoint(u16),
    #[error("id_token verification failed: {0}")]
    IdToken(String),
    #[error("no usable JWKS key for kid {0:?}")]
    NoJwk(Option<String>),
    #[error("state mismatch — possible CSRF, login aborted")]
    StateMismatch,
    #[error("PKCE verifier rejected by the IdP")]
    PkceRejected,
    #[error("id_token missing or empty email claim")]
    MissingEmail,
    #[error("storage: {0}")]
    Storage(String),
}

impl From<IamError> for OidcError {
    fn from(e: IamError) -> Self {
        OidcError::Storage(e.to_string())
    }
}

impl From<reqwest::Error> for OidcError {
    fn from(e: reqwest::Error) -> Self {
        OidcError::Transport(e.to_string())
    }
}

/// Select the jsonwebtoken CryptoProvider explicitly (idempotent).
/// The workspace enables BOTH providers via feature unification
/// (jsonwebtoken pulls aws-lc-rs; other crates pull rust_crypto), so
/// without this every sign/verify panics with "Could not
/// automatically determine the process-level CryptoProvider".
pub fn init_jwt_crypto() {
    if jsonwebtoken::crypto::CryptoProvider::try_get_default().is_none() {
        // Err = another thread installed one first — either way a
        // provider IS installed, which is all this function promises.
        let _ = jsonwebtoken::crypto::aws_lc::DEFAULT_PROVIDER.install_default();
    }
}

fn random_b64url(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).expect("system RNG");
    b64url(&buf)
}

/// Standard base64url WITHOUT padding (JWT/JWKS/PKCE conventions).
fn b64url(data: &[u8]) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((data.len() * 4).div_ceil(3));
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        let chars = [
            CHARS[(n >> 18) as usize & 63],
            CHARS[(n >> 12) as usize & 63],
            if chunk.len() > 1 {
                CHARS[(n >> 6) as usize & 63]
            } else {
                b'='
            },
            if chunk.len() > 2 {
                CHARS[n as usize & 63]
            } else {
                b'='
            },
        ];
        for c in chars {
            if c != b'=' {
                out.push(c as char);
            }
        }
    }
    out
}

/// One SSO attempt: state (CSRF) + verifier (PKCE). The challenge
/// travels in the authorize URL; the verifier NEVER leaves the client
/// until the token exchange.
#[derive(Debug, Clone)]
pub struct PkceChallenge {
    pub state: String,
    pub verifier: String,
    pub challenge_s256: String,
}

impl Default for PkceChallenge {
    fn default() -> Self {
        Self::new()
    }
}

impl PkceChallenge {
    pub fn new() -> Self {
        let verifier = random_b64url(48); // 64 b64url chars — RFC 7636 length OK
        let digest = Sha256::digest(verifier.as_bytes());
        Self {
            state: random_b64url(24),
            challenge_s256: b64url(&digest),
            verifier,
        }
    }

    /// RFC 7636 §4.2: challenge = BASE64URL(SHA256(ASCII(verifier))).
    pub fn verify_pair(verifier: &str, challenge: &str) -> bool {
        let digest = Sha256::digest(verifier.as_bytes());
        b64url(&digest) == challenge
    }
}

/// Deployment-provided OIDC endpoints (from the secrets vault per
/// ADR-033; never hard-coded).
#[derive(Debug, Clone)]
pub struct OidcConfig {
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
    pub redirect_uri: String,
    pub jwks_url: String,
}

/// Build the authorize redirect URL (RFC 6749 §4.1.1 + RFC 7636 §4.3).
pub fn authorize_url(config: &OidcConfig, pkce: &PkceChallenge) -> String {
    let mut url = format!(
        "{}/authorize?response_type=code&client_id={}&redirect_uri={}&scope=openid%20email%20profile&state={}&code_challenge={}&code_challenge_method=S256",
        config.issuer.trim_end_matches('/'),
        urlencode(&config.client_id),
        urlencode(&config.redirect_uri),
        urlencode(&pkce.state),
        urlencode(&pkce.challenge_s256),
    );
    let _ = &mut url;
    url
}

fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

#[derive(Debug, Deserialize)]
pub struct TokenResponse {
    pub access_token: String,
    pub id_token: String,
    pub token_type: String,
}

/// Exchange the authorization code (RFC 6749 §4.1.3) with the PKCE
/// verifier. The IdP enforces S256(verifier) == stored challenge.
pub fn exchange_code(
    config: &OidcConfig,
    code: &str,
    pkce: &PkceChallenge,
) -> Result<TokenResponse, OidcError> {
    let client = reqwest::blocking::Client::new();
    let url = format!("{}/token", config.issuer.trim_end_matches('/'));
    // Form body built by hand — default-features=false reqwest has no
    // urlencoded helper, and the wire format is one line of encoding.
    let body = [
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", config.redirect_uri.as_str()),
        ("client_id", config.client_id.as_str()),
        ("client_secret", config.client_secret.as_str()),
        ("code_verifier", pkce.verifier.as_str()),
    ]
    .map(|(k, v)| format!("{}={}", urlencode(k), urlencode(v)))
    .join("&");
    let resp = client
        .post(&url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(body)
        .send()?;
    if !resp.status().is_success() {
        return Err(OidcError::TokenEndpoint(resp.status().as_u16()));
    }
    Ok(resp.json()?)
}

/// The claims LBAP requires from an id_token.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct IdTokenClaims {
    pub iss: String,
    pub sub: String,
    pub aud: String,
    pub exp: i64,
    pub email: Option<String>,
    pub name: Option<String>,
}

/// Verify the id_token: signature against the IdP's JWKS (EdDSA or
/// RS256 per key), then iss/aud/exp. Returns the verified claims.
pub fn verify_id_token(
    id_token: &str,
    jwks_url: &str,
    expected_issuer: &str,
    expected_audience: &str,
) -> Result<IdTokenClaims, OidcError> {
    init_jwt_crypto();
    // Which key signed it?
    let header = jsonwebtoken::decode_header(id_token)
        .map_err(|e| OidcError::IdToken(format!("header: {e}")))?;
    let client = reqwest::blocking::Client::new();
    let jwks: JwkSet = client.get(jwks_url).send()?.json()?;
    let jwk: &Jwk = jwks
        .keys
        .iter()
        .find(|k| match (&header.kid, k.common.key_id.as_deref()) {
            (Some(want), Some(have)) => want == have,
            (None, _) => true,
            (Some(_), None) => false,
        })
        .ok_or_else(|| OidcError::NoJwk(header.kid.clone()))?;
    let alg = header.alg;
    let key = DecodingKey::from_jwk(jwk).map_err(|e| OidcError::IdToken(format!("jwk: {e}")))?;
    let mut validation = Validation::new(alg);
    validation.set_issuer(&[expected_issuer]);
    validation.set_audience(&[expected_audience]);
    // exp is enforced by jsonwebtoken by default (leeway 60s; keep
    // honest — set it to 0 so an expired token fails immediately).
    validation.leeway = 0;
    let data = decode::<IdTokenClaims>(id_token, &key, &validation)
        .map_err(|e| OidcError::IdToken(format!("claims: {e}")))?;
    // The `aud` claim can be a string or list — jsonwebtoken handles
    // both; our struct records the string form.
    Ok(data.claims)
}

/// Complete SSO login: verify the token, then bind-or-create the user
/// by email. OIDC-only users get NO password (password login stays
/// impossible for them). Returns whether a new user was provisioned.
pub fn login_with_oidc(
    db: &Db,
    config: &OidcConfig,
    code: &str,
    pkce: &PkceChallenge,
    returned_state: &str,
) -> Result<(storage::iam::UserRow, bool), OidcError> {
    // CSRF: state must match what WE generated (constant-time-ish
    // compare is unnecessary — state is 192-bit random and single-use
    // per attempt).
    if returned_state != pkce.state {
        return Err(OidcError::StateMismatch);
    }
    let tokens = exchange_code(config, code, pkce)?;
    let claims = verify_id_token(
        &tokens.id_token,
        &config.jwks_url,
        &config.issuer,
        &config.client_id,
    )?;
    let email = claims.email.clone().ok_or(OidcError::MissingEmail)?;
    let display_name = claims.name.unwrap_or_else(|| email.clone());
    match IamStore::get_user_by_email(db, &email)? {
        Some(user) => {
            // Re-login of an existing identity; status still enforced.
            if user.status != storage::iam::USER_ACTIVE {
                return Err(OidcError::Storage("user disabled".into()));
            }
            IamStore::audit(
                db,
                Some(&user.id),
                None,
                "auth.oidc_login",
                &email,
                &format!("{{\"sub\":\"{}\"}}", claims.sub),
            )?;
            Ok((user, false))
        }
        None => {
            let user = IamStore::create_user(db, &email, &display_name, None, false)?;
            IamStore::audit(
                db,
                Some(&user.id),
                None,
                "auth.oidc_provision",
                &email,
                &format!("{{\"sub\":\"{}\"}}", claims.sub),
            )?;
            Ok((user, true))
        }
    }
}
