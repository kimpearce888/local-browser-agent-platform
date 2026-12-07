//! mTLS bootstrap (ADR-042 §2): PEM-shaped identities built into tonic
//! TLS configs. The coordinator refuses to serve without a server
//! identity + client CA, and the client refuses to dial without CA +
//! identity — there is no TLS=off mode. Tests mint real certificates
//! with rcgen; production supplies PEMs from the secret vault.

use tonic::transport::{Certificate, Identity};

/// Select the rustls CryptoProvider explicitly (idempotent). The
/// workspace pulls BOTH providers (reqwest -> aws-lc-rs, older ring
/// uses elsewhere), so rustls cannot auto-detect one — without this,
/// every TLS setup panics with "Could not automatically determine the
/// process-level CryptoProvider". aws-lc-rs is chosen deliberately:
/// ring's provider is deprecated in rustls 0.23.48 (no post-quantum
/// algorithms) and aws-lc-rs is already compiled into the workspace
/// via reqwest, so this adds no new build cost.
pub fn init_crypto() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

/// PEM pair for one side of the TLS handshake.
#[derive(Debug, Clone)]
pub struct IdentityPem {
    pub cert_pem: String,
    pub key_pem: String,
}

/// Server-side: server identity + the CA whose signed client certs are
/// REQUIRED (mutual TLS).
#[derive(Debug, Clone)]
pub struct ServerIdentity {
    pub identity: Identity,
    pub client_ca_root: Certificate,
}

/// Client-side (worker): its enrolled identity + the coordinator CA
/// root + the DNS name that must match the server cert's SAN.
#[derive(Debug, Clone)]
pub struct ClientIdentity {
    pub identity: Identity,
    pub ca_certificate: Certificate,
    pub domain_name: String,
}

/// Build the server identity. Panics-free: invalid PEMs are returned
/// as-is to tonic, which rejects them at tls_config time with a clear
/// error.
pub fn server_identity(server: IdentityPem, client_ca_pem: &str) -> ServerIdentity {
    ServerIdentity {
        identity: Identity::from_pem(server.cert_pem, server.key_pem),
        client_ca_root: Certificate::from_pem(client_ca_pem),
    }
}

/// Build the worker identity. `domain_name` must match the server
/// certificate's SAN (tests use "localhost").
pub fn client_identity(
    client: IdentityPem,
    ca_pem: &str,
    domain_name: impl Into<String>,
) -> ClientIdentity {
    ClientIdentity {
        identity: Identity::from_pem(client.cert_pem, client.key_pem),
        ca_certificate: Certificate::from_pem(ca_pem),
        domain_name: domain_name.into(),
    }
}
