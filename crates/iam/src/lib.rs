//! LBAP v5.0 OIDC Authorization-Code + PKCE (RFC 7636, S256) SSO
//! client over the IAM storage plane (M4-03, ADR-043 §4).
//!
//! The flow is REAL: a state+code_verifier pair is generated, the
//! authorize URL carries the S256 challenge, the code exchange is an
//! HTTP POST to the IdP's token endpoint, and the returned `id_token`
//! is verified against the IdP's JWKS (EdDSA-Ed25519 in tests — real
//! signature verification, issuer/audience/expiry enforced) before the
//! user is bound/created by email claim. `crates/iam` is the only
//! place that speaks OIDC; the storage plane stays transport-free.

pub mod oidc;
pub mod snapshot;

pub use oidc::{
    authorize_url, exchange_code, login_with_oidc, verify_id_token, IdTokenClaims, OidcConfig,
    OidcError, PkceChallenge, TokenResponse,
};
pub use snapshot::{backup_to_path, restore_from_path, RestoreSummary};
