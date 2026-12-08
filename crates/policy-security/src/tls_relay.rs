//! Local TLS terminating relay ("Evervault-style" inbound
//! interception, M4-04, ADR-044 §3): a REAL rcgen local CA issues
//! per-host leaves on demand, a REAL tokio-rustls server terminates
//! the browser's TLS with SNI-selected certificates, and the
//! decrypted stream passes through the SAME `gate_request` policy
//! plane as plain HTTP — no TLS bypass. The relay NEVER persists
//! bodies (no-passthrough logging rule) and scrubs Luhn-valid PAN
//! runs from any in-memory inspection string.
//!
//! Honest boundary (ADR-044): upstream forwarding here targets the
//! configured origin over PLAIN loopback HTTP in tests — production
//! upstream TLS rides the existing egress proxy chain. Cloud
//! tokenization backends are future provider adapters behind the
//! same zero-PAN types.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rcgen::{
    CertificateParams, CertifiedIssuer, DnType, ExtendedKeyUsagePurpose, KeyPair, KeyUsagePurpose,
    SanType, SerialNumber, PKCS_ECDSA_P256_SHA256,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsAcceptor;

use crate::egress::HostDenyList;

#[derive(Debug, thiserror::Error)]
pub enum RelayError {
    #[error("io: {0}")]
    Io(String),
    #[error("tls handshake failed: {0}")]
    Tls(String),
    #[error("request blocked by policy: {0}")]
    PolicyBlocked(String),
    #[error("http framing: {0}")]
    Framing(String),
}

/// The LOCAL root CA (ADR-044 §3): self-signed, cert-sign capable,
/// one CommonName that the NSS injection also uses as the trust
/// nickname so cert↔trust binding matches by construction.
impl std::fmt::Debug for LocalCa {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let leaves = self.leaves.lock().expect("leaf lock").len();
        f.debug_struct("LocalCa")
            .field("common_name", &self.common_name)
            .field("cached_leaves", &leaves)
            .finish_non_exhaustive()
    }
}

/// host → (cert DER, key DER); minted once, reused forever.
type LeafPair = Arc<(Vec<u8>, Vec<u8>)>;
type LeafCache = Mutex<HashMap<String, LeafPair>>;

pub struct LocalCa {
    issuer: CertifiedIssuer<'static, KeyPair>,
    pub ca_der: Vec<u8>,
    pub common_name: String,
    pub serial: [u8; 8],
    leaves: LeafCache,
}

impl LocalCa {
    /// Generate the CA. `common_name` doubles as the NSS nickname.
    pub fn generate(common_name: &str) -> Result<Self, RelayError> {
        let ca_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
            .map_err(|e| RelayError::Tls(format!("ca key: {e}")))?;
        let mut ca_params = CertificateParams::new(Vec::<String>::new())
            .map_err(|e| RelayError::Tls(format!("ca params: {e}")))?;
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        ca_params.key_usages = vec![
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::CrlSign,
            KeyUsagePurpose::DigitalSignature,
        ];
        ca_params
            .distinguished_name
            .push(DnType::CommonName, common_name);
        let issuer = CertifiedIssuer::self_signed(ca_params, ca_key)
            .map_err(|e| RelayError::Tls(format!("ca self sign: {e}")))?;
        let ca_der = issuer.der().to_vec();
        // Deterministic serial derivation from the CN (bounded, stable
        // per CA identity; NOT a security property — just uniqueness).
        let mut serial = [0u8; 8];
        let mut hash = 0xcbf29ce484222325u64;
        for b in common_name.as_bytes() {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        serial.copy_from_slice(&hash.to_be_bytes());
        Ok(Self {
            issuer,
            ca_der,
            common_name: common_name.to_string(),
            serial,
            leaves: Mutex::new(HashMap::new()),
        })
    }

    /// The CA serial as a u64 (the NSS trust binding uses it).
    pub const fn serial_as_u64(&self) -> u64 {
        u64::from_be_bytes(self.serial)
    }

    /// Mint (or reuse) the leaf for one host: SAN-bound, ServerAuth,
    /// serial derived from the host name.
    pub fn leaf_for_host(&self, host: &str) -> Result<LeafPair, RelayError> {
        if let Some(hit) = self.leaves.lock().expect("leaf lock").get(host) {
            return Ok(Arc::clone(hit));
        }
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
            .map_err(|e| RelayError::Tls(format!("leaf key: {e}")))?;
        let mut params = CertificateParams::new(Vec::<String>::new())
            .map_err(|e| RelayError::Tls(format!("leaf params: {e}")))?;
        params.subject_alt_names = vec![SanType::DnsName(
            host.split(':')
                .next()
                .unwrap_or(host)
                .try_into()
                .map_err(|e| RelayError::Tls(format!("san: {e}")))?,
        )];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.serial_number = Some(SerialNumber::from_slice(&sha8(host)));
        let cert = params
            .signed_by(&key, &self.issuer)
            .map_err(|e| RelayError::Tls(format!("leaf sign: {e}")))?;
        let pair = Arc::new((cert.der().to_vec(), key.serialize_der()));
        self.leaves
            .lock()
            .expect("leaf lock")
            .insert(host.to_string(), Arc::clone(&pair));
        Ok(pair)
    }
}

fn sha8(data: &str) -> [u8; 8] {
    let mut hash = 0xcbf29ce484222325u64;
    for b in data.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash.to_be_bytes()
}

/// SNI-aware resolver: each handshake gets the leaf for the host the
/// client actually asked for — the same behavior Chromium sees from a
/// real MITM proxy.
#[derive(Debug)]
struct SniLeafResolver {
    ca: Arc<LocalCa>,
}

impl ResolvesServerCert for SniLeafResolver {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        // rustls 0.23.48 hands the SNI over as a plain &str.
        let host = hello.server_name()?.to_string();
        let pair = self.ca.leaf_for_host(&host).ok()?;
        let cert = CertificateDer::from(pair.0.clone());
        let key = PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(pair.1.clone()));
        // any_supported_type already returns Arc<dyn SigningKey>.
        let signer = rustls::crypto::ring::sign::any_supported_type(&key).ok()?;
        Some(Arc::new(CertifiedKey::new(vec![cert], signer)))
    }
}

/// The decision record for one relayed request (what the relay ACTED
/// on — never a body copy).
#[derive(Debug, Clone, PartialEq)]
pub enum RelayDecision {
    /// Allowed and forwarded upstream.
    Forwarded {
        host: String,
        method: String,
        path: String,
    },
    /// Blocked by the egress gate; the client gets a plain 403.
    Blocked { host: String, reason: String },
}

/// Select the rustls CryptoProvider explicitly (idempotent; mirrors
/// cluster::tls::init_crypto — the workspace compiles BOTH ring and
/// aws-lc-rs, so auto-detection panics).
pub fn init_crypto() {
    // ring is deliberate for the relay's P-256 leaf minting; the
    // deprecation notice (no post-quantum support) is irrelevant for a
    // LOCAL interception CA that never leaves the machine.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Serve ONE connection: TLS handshake (SNI leaf), read one HTTP/1.1
/// request head, gate it, forward to `upstream_base` (loopback origin
/// in tests), copy the response back. This is the honest core loop —
/// a full HTTP/2 or streaming proxy is out of scope for M4-04.
pub async fn serve_once(
    conn: TcpStream,
    ca: &Arc<LocalCa>,
    deny: &HostDenyList,
    upstream_base: &str,
) -> Result<RelayDecision, RelayError> {
    let rustls_config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(SniLeafResolver { ca: Arc::clone(ca) }));
    let acceptor = TlsAcceptor::from(Arc::new(rustls_config));
    let mut tls = acceptor
        .accept(conn)
        .await
        .map_err(|e| RelayError::Tls(e.to_string()))?;

    // Read the request head (bounded).
    let mut head = Vec::with_capacity(512);
    let mut byte = [0u8; 1];
    loop {
        let n = tls
            .read(&mut byte)
            .await
            .map_err(|e| RelayError::Io(e.to_string()))?;
        if n == 0 {
            return Err(RelayError::Framing("closed before head end".into()));
        }
        head.push(byte[0]);
        if head.ends_with(b"\r\n\r\n") || head.len() > 8192 {
            break;
        }
    }
    let head_str = String::from_utf8_lossy(&head).to_string();
    let mut lines = head_str.lines();
    let request_line = lines
        .next()
        .ok_or_else(|| RelayError::Framing("empty".into()))?
        .to_string();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_uppercase();
    let path = parts.next().unwrap_or("/").to_string();
    let mut host = String::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("host") {
                host = v.trim().to_string();
            }
        }
    }
    if host.is_empty() {
        return Err(RelayError::Framing("missing Host header".into()));
    }
    let host_only = host.split(':').next().unwrap_or(&host).to_string();

    // THE policy plane — same gate as plain HTTP (ADR-044 §3).
    let gate = gate_request(&SessionPolicyView { deny: deny.clone() }, &host_only, &path);
    let decision = match gate {
        Gate::Allow => RelayDecision::Forwarded {
            host: host_only.clone(),
            method: method.clone(),
            path: path.clone(),
        },
        Gate::Deny(reason) => {
            let body = format!("403 relay: {reason}\r\n");
            let response = format!(
                "HTTP/1.1 403 Forbidden\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            tls.write_all(response.as_bytes())
                .await
                .map_err(|e| RelayError::Io(e.to_string()))?;
            tls.flush()
                .await
                .map_err(|e| RelayError::Io(e.to_string()))?;
            // close_notify: a clean TLS EOF, not an error on the client.
            tls.shutdown()
                .await
                .map_err(|e| RelayError::Io(e.to_string()))?;
            return Ok(RelayDecision::Blocked {
                host: host_only,
                reason,
            });
        }
    };

    // Forward upstream over PLAIN loopback (documented boundary), then
    // pipe the response back through TLS. No body logging anywhere.
    let mut upstream = TcpStream::connect(upstream_base)
        .await
        .map_err(|e| RelayError::Io(format!("upstream {upstream_base}: {e}")))?;
    let forwarded =
        format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    upstream
        .write_all(forwarded.as_bytes())
        .await
        .map_err(|e| RelayError::Io(e.to_string()))?;
    let mut response = Vec::with_capacity(1024);
    upstream
        .read_to_end(&mut response)
        .await
        .map_err(|e| RelayError::Io(e.to_string()))?;
    tls.write_all(&response)
        .await
        .map_err(|e| RelayError::Io(e.to_string()))?;
    tls.flush()
        .await
        .map_err(|e| RelayError::Io(e.to_string()))?;
    tls.shutdown()
        .await
        .map_err(|e| RelayError::Io(e.to_string()))?;
    Ok(decision)
}

/// Minimal view over the deny list that `gate_request` accepts — the
/// relay reuses the egress policy verbatim (no second policy format).
struct SessionPolicyView {
    deny: HostDenyList,
}

pub enum Gate {
    Allow,
    Deny(String),
}

/// Convenience gate: deny-list membership only (the relay adds no
/// policy of its own — PSD §3.4 keeps ONE policy plane).
fn gate_request(view: &SessionPolicyView, host: &str, _path: &str) -> Gate {
    if view.deny.is_blocked(host) {
        Gate::Deny(format!("host '{host}' is on the deny list"))
    } else {
        Gate::Allow
    }
}

/// Luhn check for the zero-PAN scrubber (ADR-044 §3b): used before any
/// string can leave the relay's in-memory path.
pub fn luhn_valid(digits: &str) -> bool {
    if digits.len() < 13 || digits.len() > 19 || !digits.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    let mut sum = 0u32;
    let mut double = false;
    for ch in digits.chars().rev() {
        let mut d = ch as u32 - b'0' as u32;
        if double {
            d *= 2;
            if d > 9 {
                d -= 9;
            }
        }
        sum += d;
        double = !double;
    }
    sum.is_multiple_of(10)
}

/// Scrub PAN runs from a string: any Luhn-valid 13–19 digit run is
/// replaced with `[REDACTED]` — the ONLY transform the relay applies
/// before logging/inspection (bodies themselves are never kept).
pub fn scrub_pan(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut run = String::new();
    for (i, ch) in text.char_indices() {
        if ch.is_ascii_digit() {
            run.push(ch);
        } else {
            if !run.is_empty() {
                if luhn_valid(&run) {
                    out.push_str("[REDACTED]");
                } else {
                    out.push_str(&run);
                }
                run.clear();
            }
            out.push(ch);
            let _ = i;
        }
    }
    if luhn_valid(&run) {
        out.push_str("[REDACTED]");
    } else {
        out.push_str(&run);
    }
    let _ = bytes;
    out
}
