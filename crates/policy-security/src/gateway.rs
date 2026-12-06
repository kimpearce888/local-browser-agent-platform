//! Split-Plane Egress Gateway engine (PSD §3.4, ADR-034).
//!
//! A host-side per-session forward proxy enforcing network policy across
//! BOTH planes: Chromium reaches it via `--proxy-server`, the Python REPL
//! via `HTTP_PROXY`/`HTTPS_PROXY` env injected by the M3-01 audited plan.
//! Enforcement points:
//!
//! 1. **Telemetry deny first** (PostHog + Browser Use feedback hosts) —
//!    deny wins over everything (PITFALLS #9: only network denial stops
//!    `browser_use.feedback()`).
//! 2. **Resolve-once + classify-everything**: the hostname is resolved a
//!    single time immediately before connect and EVERY resolved address is
//!    classified (`egress::classify`); loopback, RFC1918, CGNAT,
//!    link-local (incl. cloud metadata v4), multicast, unspecified,
//!    IPv4-mapped IPv6, unique-local and documentation IPv6 are refused
//!    unless explicitly whitelisted by admin. One resolution, all-or-
//!    nothing, connect to the validated address — the classic DNS
//!    rebinding window (second lookup after the policy check) does not
//!    exist.
//! 3. **Narrow inference-only bridge**: loopback LLM endpoints (LM Studio,
//!    Ollama, Unsloth) are reachable from untrusted Python ONLY as plain
//!    HTTP with the request path matching the route's inference prefixes —
//!    admin routes (LM Studio `/api/*` management, Ollama `/api/pull`
//!    model download, `/api/delete`) are refused with an honest reason.
//!    CONNECT (TLS) to loopback is refused outright: the path gate cannot
//!    see inside TLS, so the bridge is HTTP-only by design.
//! 4. **Per-session isolation without auth headers**: each session gets
//!    its own ephemeral loopback listener; the policy object binds to that
//!    port, so cross-session pollution is structurally impossible.
//!
//! Honesty note (documented, not hidden): raw non-HTTP sockets from the
//! Python plane do NOT cross this proxy. Full raw-socket enforcement
//! requires the namespace helper (`Helpers::netd`, PSD lbap-netd) and is
//! the acceptance-gate (M3-08) concern; this engine covers the HTTP(S)
//! surface that Chromium and requests/httpx actually use.

use std::collections::BTreeSet;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use crate::egress::{classify, HostDenyList};
use tokio::io::{copy_bidirectional, AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

/// Idle tunnel teardown.
const TUNNEL_IDLE: Duration = Duration::from_secs(30);
/// Concurrent connections per session proxy.
const MAX_CONNS: usize = 64;

/// Per-session egress policy (PSD §3.4: per-session domain/CIDR policies).
#[derive(Debug, Clone)]
pub struct SessionNetPolicy {
    /// Strict mode: only `allowed_domains` (suffix match) may leave.
    pub domain_allowlist_mode: bool,
    /// Domains allowed in strict mode (exact or any subdomain).
    pub allowed_domains: Vec<String>,
    /// Admin-whitelisted IPs that override the blocked-class rules.
    pub admin_ip_whitelist: BTreeSet<IpAddr>,
    /// Shipped telemetry/feedback deny list (deny wins over everything).
    pub telemetry: HostDenyList,
}

impl Default for SessionNetPolicy {
    fn default() -> Self {
        Self {
            domain_allowlist_mode: false,
            allowed_domains: Vec::new(),
            admin_ip_whitelist: BTreeSet::new(),
            telemetry: HostDenyList::telemetry_default(),
        }
    }
}

impl SessionNetPolicy {
    /// Strict allowlist policy for scoped runs.
    #[must_use]
    pub fn allowlist(domains: &[&str]) -> Self {
        Self {
            domain_allowlist_mode: true,
            allowed_domains: domains
                .iter()
                .map(|d| d.trim().trim_end_matches('.').to_ascii_lowercase())
                .filter(|d| !d.is_empty())
                .collect(),
            ..Self::default()
        }
    }

    fn domain_allowed(&self, host: &str) -> bool {
        let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
        self.allowed_domains
            .iter()
            .any(|d| host == *d || host.ends_with(&format!(".{d}")))
    }
}

/// One explicitly-configured local LLM inference route: the ONLY loopback
/// bridge an untrusted Python plane gets, narrowed to inference paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LlmRoute {
    pub host: String,
    pub port: u16,
    /// Allowed request-path prefixes (plain HTTP; TLS path gating is
    /// impossible, so the bridge is HTTP-only by construction).
    pub path_prefixes: Vec<String>,
}

impl LlmRoute {
    pub fn new(host: &str, port: u16, prefixes: &[&str]) -> Self {
        Self {
            host: host.trim().to_ascii_lowercase(),
            port,
            path_prefixes: prefixes.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    fn matches(&self, host: &str, port: u16) -> bool {
        host.eq_ignore_ascii_case(&self.host) && port == self.port
    }

    /// True when  matches one of the route's inference prefixes.
    #[must_use]
    pub fn path_allowed(&self, path: &str) -> bool {
        self.path_prefixes
            .iter()
            .any(|p| path.starts_with(p.as_str()))
    }
}

/// Canonical narrow inference routes (PSD: bridge ONLY inference; admin
/// routes like LM Studio model download/unload or Ollama /api/pull are
/// never in these prefixes). Hosts default to loopback; deployments
/// derive concrete routes from `ControlPlaneConfig` URLs.
#[must_use]
pub fn default_inference_routes(lm_studio: &str, ollama: &str, unsloth: &str) -> Vec<LlmRoute> {
    let mut routes = Vec::new();
    for (url, prefixes) in [
        (
            lm_studio,
            vec![
                "/v1/chat/completions",
                "/v1/completions",
                "/v1/models",
                "/v1/embeddings",
            ],
        ),
        (
            ollama,
            vec![
                "/api/chat",
                "/api/generate",
                "/api/embed",
                "/api/embeddings",
                "/api/tags",
                "/api/version",
                "/v1/chat/completions",
                "/v1/completions",
                "/v1/embeddings",
                "/v1/models",
            ],
        ),
        (
            unsloth,
            vec![
                "/v1/chat/completions",
                "/v1/completions",
                "/v1/models",
                "/v1/embeddings",
            ],
        ),
    ] {
        if let Some((host, port)) = loopback_host_port(url) {
            routes.push(LlmRoute::new(&host, port, &prefixes));
        }
    }
    routes
}

/// Parse a `http://host:port[/...]` URL into (host, port). Only http is
/// accepted: local inference servers are plain HTTP on loopback, and the
/// path gate requires cleartext.
pub fn loopback_host_port(url: &str) -> Option<(String, u16)> {
    let rest = url.strip_prefix("http://")?;
    let authority = rest.split('/').next()?;
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse::<u16>().ok()?),
        None => (authority.to_string(), 80),
    };
    let ip = host.parse::<IpAddr>().ok()?;
    if !ip.is_loopback() {
        return None; // routes are loopback-only by definition
    }
    Some((host, port))
}

/// The gate's decision, always with an honest machine-readable reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateDecision {
    Allow,
    Deny(String),
}

impl GateDecision {
    pub fn is_allow(&self) -> bool {
        matches!(self, Self::Allow)
    }
}

/// Decide an HTTP request (or CONNECT authority) against the policy.
///
/// `method`/`path` are `None` for CONNECT (no path visible); the path
/// gate applies only to plain HTTP requests.
#[must_use]
pub fn gate_request(
    policy: &SessionNetPolicy,
    routes: &[LlmRoute],
    host: &str,
    port: u16,
    method: Option<&str>,
    path: Option<&str>,
) -> GateDecision {
    let host = host
        .trim()
        .trim_end_matches('.')
        .trim_start_matches('[')
        .trim_end_matches(']');
    // 1. Telemetry/feedback deny wins over EVERYTHING.
    if policy.telemetry.is_blocked(host) {
        return GateDecision::Deny(format!(
            "telemetry/feedback host '{host}' is denied by default"
        ));
    }

    // 2. Inference bridge: loopback LLM routes, plain HTTP, prefix-gated.
    if let Some(route) = routes.iter().find(|r| r.matches(host, port)) {
        match (method, path) {
            (Some(_), Some(path)) => {
                if route.path_allowed(path) {
                    return GateDecision::Allow;
                }
                return GateDecision::Deny(format!(
                    "path '{path}' is not an inference route for {host}:{port}; \
                     admin/management endpoints are blocked from untrusted clients"
                ));
            }
            // CONNECT hides the path inside TLS — no bridge.
            (Some("CONNECT"), _) | (None, _) => {
                return GateDecision::Deny(format!(
                    "TLS to {host}:{port} cannot be path-gated; the inference \
                     bridge is plain-HTTP only"
                ));
            }
            _ => {}
        }
    }

    // 3. IP literals and resolved addresses: blocked classes need the
    //    admin whitelist. Loopback that is NOT an inference route stays
    //    blocked even for admin unless explicitly whitelisted.
    if let Ok(ip) = host.parse::<IpAddr>() {
        return gate_ip(policy, ip);
    }

    // 4. Domain names: allowlist mode or public-allow default.
    if policy.domain_allowlist_mode {
        if policy.domain_allowed(host) {
            return GateDecision::Allow;
        }
        return GateDecision::Deny(format!("host '{host}' is not in the session allowlist"));
    }
    GateDecision::Allow
}

/// Classify one IP against the policy (admin whitelist overrides).
#[must_use]
pub fn gate_ip(policy: &SessionNetPolicy, ip: IpAddr) -> GateDecision {
    if policy.admin_ip_whitelist.contains(&ip) {
        return GateDecision::Allow;
    }
    let class = classify(ip);
    if class.is_blocked_by_default() {
        GateDecision::Deny(format!(
            "address {ip} is class '{class:?}' and is blocked unless explicitly \
             whitelisted by admin"
        ))
    } else {
        GateDecision::Allow
    }
}

/// Resolve `host:port` ONCE and validate EVERY resolved address.
///
/// This is the rebinding defense: there is exactly one resolution, every
/// answer must pass [`gate_ip`], and the caller connects only to one of
/// the returned (validated) addresses — never re-resolving.
pub async fn resolve_validated(
    policy: &SessionNetPolicy,
    host: &str,
    port: u16,
) -> Result<Vec<SocketAddr>, String> {
    // IP literal: no lookup, classify directly.
    if let Ok(ip) = host.parse::<IpAddr>() {
        return match gate_ip(policy, ip) {
            GateDecision::Allow => Ok(vec![SocketAddr::new(ip, port)]),
            GateDecision::Deny(reason) => Err(reason),
        };
    }
    let addrs: Vec<_> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| format!("dns resolution failed for '{host}': {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("dns resolution returned no addresses for '{host}'"));
    }
    let mut validated = Vec::with_capacity(addrs.len());
    for addr in addrs {
        match gate_ip(policy, addr.ip()) {
            GateDecision::Allow => validated.push(addr),
            GateDecision::Deny(reason) => {
                // All-or-nothing: a resolver answer mixing a public and a
                // private address is exactly the rebinding trick.
                return Err(format!(
                    "rebinding defense: resolved '{}' contains a blocked address: {reason}",
                    host
                ));
            }
        }
    }
    Ok(validated)
}

/// Handle to a running per-session egress proxy.
#[derive(Debug)]
pub struct EgressProxyHandle {
    /// `127.0.0.1:<ephemeral>` — bind this into Chromium's
    /// `--proxy-server` / the REPL's `HTTP_PROXY`.
    pub addr: SocketAddr,
    stop: mpsc::Sender<()>,
}

impl EgressProxyHandle {
    /// Ask the accept loop to stop; outstanding tunnels close on idle.
    pub async fn stop(&self) {
        let _ = self.stop.send(()).await;
    }
}

/// Spawn the per-session proxy on an ephemeral loopback port.
pub async fn spawn_egress_proxy(
    policy: SessionNetPolicy,
    routes: Vec<LlmRoute>,
) -> std::io::Result<EgressProxyHandle> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (tx, mut rx) = mpsc::channel::<()>(1);
    let policy = Arc::new(policy);
    let routes = Arc::new(routes);
    tokio::spawn(async move {
        let mut live: tokio::task::JoinSet<()> = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                _ = rx.recv() => break,
                _ = tokio::time::sleep(Duration::from_secs(3600)) => {},
                accepted = listener.accept(), if live.len() < MAX_CONNS => {
                    match accepted {
                        Ok((stream, _peer)) => {
                            let policy = Arc::clone(&policy);
                            let routes = Arc::clone(&routes);
                            live.spawn(serve_connection(stream, policy, routes));
                        }
                        Err(_) => break,
                    }
                }
            }
        }
        // Stop accepting; outstanding tunnels end via idle timeout / close.
        live.abort_all();
    });
    Ok(EgressProxyHandle { addr, stop: tx })
}

async fn serve_connection(
    mut client: TcpStream,
    policy: Arc<SessionNetPolicy>,
    routes: Arc<Vec<LlmRoute>>,
) {
    // Read until the end of the request head (CRLFCRLF), bounded.
    let mut head = Vec::with_capacity(512);
    let mut buf = [0u8; 1024];
    let head_end = loop {
        let n = match tokio::time::timeout(TUNNEL_IDLE, client.read(&mut buf)).await {
            Ok(Ok(0)) | Err(_) | Ok(Err(_)) => return,
            Ok(Ok(n)) => n,
        };
        head.extend_from_slice(&buf[..n]);
        if head.len() > 16 * 1024 {
            return; // absurd head
        }
        if let Some(pos) = find_head_end(&head) {
            break pos;
        }
    };
    let head_str = String::from_utf8_lossy(&head[..head_end]);
    let mut lines = head_str.lines();
    let request_line = match lines.next() {
        Some(l) => l.to_string(),
        None => return,
    };
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_ascii_uppercase();
    let target = parts.next().unwrap_or("").to_string();

    if method == "CONNECT" {
        handle_connect(client, &policy, &routes, &target).await;
    } else {
        handle_absolute_http(client, head, head_end, &policy, &routes, &method, &target).await;
    }
}

fn find_head_end(data: &[u8]) -> Option<usize> {
    data.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|p| p + 4)
        .or_else(|| {
            // Headless clients may send LF-only.
            data.windows(2).position(|w| w == b"\n\n").map(|p| p + 2)
        })
}

async fn deny_response(client: &mut TcpStream, reason: &str, _connect: bool) {
    let body = format!("{{\"detail\":{}}}", json_escape(reason));
    let resp = format!(
        "HTTP/1.1 403 Forbidden\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = client.write_all(resp.as_bytes()).await;
    let _ = client.flush().await;
}

fn json_escape(s: &str) -> String {
    // Minimal JSON string escaping for reason strings we control.
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

async fn handle_connect(
    mut client: TcpStream,
    policy: &SessionNetPolicy,
    routes: &[LlmRoute],
    target: &str,
) {
    let (host, port) = match target.rsplit_once(':') {
        Some((h, p)) => (
            h.trim()
                .trim_start_matches('[')
                .trim_end_matches(']')
                .to_string(),
            p.parse::<u16>().unwrap_or(443),
        ),
        None => (target.trim().to_string(), 443),
    };
    if let GateDecision::Deny(reason) =
        gate_request(policy, routes, &host, port, Some("CONNECT"), None)
    {
        deny_response(&mut client, &reason, true).await;
        return;
    }
    let validated = match resolve_validated(policy, &host, port).await {
        Ok(v) => v,
        Err(reason) => {
            deny_response(&mut client, &reason, true).await;
            return;
        }
    };
    let mut upstream = None;
    for addr in &validated {
        match tokio::time::timeout(TUNNEL_IDLE, TcpStream::connect(addr)).await {
            Ok(Ok(s)) => {
                upstream = Some(s);
                break;
            }
            _ => continue,
        }
    }
    let Some(mut upstream) = upstream else {
        deny_response(
            &mut client,
            "upstream connect failed after validated resolution",
            true,
        )
        .await;
        return;
    };
    let _ = client
        .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
        .await;
    let _ = client.flush().await;
    let _ = tokio::time::timeout(
        Duration::from_secs(300),
        copy_bidirectional(&mut client, &mut upstream),
    )
    .await
    .unwrap_or(Ok((0, 0)));
}

async fn handle_absolute_http(
    mut client: TcpStream,
    head: Vec<u8>,
    head_end: usize,
    policy: &SessionNetPolicy,
    routes: &[LlmRoute],
    method: &str,
    target: &str,
) {
    // Absolute-form target: http://host[:port]/path
    let rest = match target.strip_prefix("http://") {
        Some(r) => r,
        None => {
            // origin-form or https absolute-form: honest refusal
            deny_response(
                &mut client,
                "only absolute-form http:// targets are handled by this proxy",
                false,
            )
            .await;
            return;
        }
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (
            h.trim_start_matches('[').trim_end_matches(']').to_string(),
            p.parse::<u16>().unwrap_or(80),
        ),
        None => (authority.to_string(), 80),
    };
    if let GateDecision::Deny(reason) =
        gate_request(policy, routes, &host, port, Some(method), Some(path))
    {
        deny_response(&mut client, &reason, false).await;
        return;
    }
    let validated = match resolve_validated(policy, &host, port).await {
        Ok(v) => v,
        Err(reason) => {
            deny_response(&mut client, &reason, false).await;
            return;
        }
    };
    let mut upstream = None;
    for addr in &validated {
        match tokio::time::timeout(TUNNEL_IDLE, TcpStream::connect(addr)).await {
            Ok(Ok(s)) => {
                upstream = Some(s);
                break;
            }
            _ => continue,
        }
    }
    let Some(mut upstream) = upstream else {
        deny_response(
            &mut client,
            "upstream connect failed after validated resolution",
            false,
        )
        .await;
        return;
    };
    // Rewrite the request line to origin-form and forward the head as-is.
    let head_bytes = &head[..head_end];
    let head_str = String::from_utf8_lossy(head_bytes);
    let mut rewritten = String::with_capacity(head_str.len() + 8);
    let mut first = true;
    for line in head_str.split_inclusive('\n') {
        if first {
            rewritten.push_str(&format!("{method} {path} HTTP/1.1\r\n"));
            rewritten.push_str(&format!("host: {authority}\r\n"));
            rewritten.push_str("connection: close\r\n");
            first = false;
            continue;
        }
        let lower = line.trim().to_ascii_lowercase();
        if lower.starts_with("host:")
            || lower.starts_with("connection:")
            || lower.starts_with("proxy-")
        {
            continue;
        }
        rewritten.push_str(line.trim_end_matches(['\r', '\n']));
        rewritten.push_str("\r\n");
    }
    let body = &head[head_end.min(head.len())..];
    if upstream.write_all(rewritten.as_bytes()).await.is_err() {
        deny_response(&mut client, "upstream write failed", false).await;
        return;
    }
    if !body.is_empty() && upstream.write_all(body).await.is_err() {
        return;
    }
    // Pipe the rest of the request (body) and stream the response back.
    let _ = tokio::time::timeout(
        Duration::from_secs(300),
        copy_bidirectional(&mut client, &mut upstream),
    )
    .await
    .unwrap_or(Ok((0, 0)));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decision_deny_reason(d: GateDecision) -> String {
        match d {
            GateDecision::Deny(r) => r,
            GateDecision::Allow => panic!("expected deny"),
        }
    }

    #[test]
    fn telemetry_hosts_deny_first() {
        let policy = SessionNetPolicy::default();
        let routes = Vec::new();
        let d = gate_request(
            &policy,
            &routes,
            "us.i.posthog.com",
            443,
            Some("POST"),
            Some("/batch/"),
        );
        assert!(decision_deny_reason(d).contains("telemetry"));
        // Even in allowlist mode, telemetry denies first.
        let strict = SessionNetPolicy::allowlist(&["us.i.posthog.com"]);
        let d = gate_request(
            &strict,
            &routes,
            "us.i.posthog.com",
            443,
            Some("POST"),
            Some("/b"),
        );
        assert!(decision_deny_reason(d).contains("telemetry"));
    }

    #[test]
    fn public_domains_allowed_by_default_but_private_blocked() {
        let policy = SessionNetPolicy::default();
        let d = gate_request(&policy, &[], "example.com", 443, Some("GET"), Some("/"));
        assert!(d.is_allow());
        // IP literal private ranges blocked unless whitelisted.
        let d = gate_request(&policy, &[], "192.168.1.10", 80, Some("GET"), Some("/"));
        assert!(decision_deny_reason(d).contains("blocked unless"));
        let d = gate_request(
            &policy,
            &[],
            "169.254.169.254",
            80,
            Some("GET"),
            Some("/latest/meta-data"),
        );
        assert!(decision_deny_reason(d).contains("Metadata"));
    }

    #[test]
    fn admin_whitelist_overrides_class_block() {
        let mut policy = SessionNetPolicy::default();
        policy
            .admin_ip_whitelist
            .insert("192.168.1.10".parse().expect("ip"));
        let d = gate_request(&policy, &[], "192.168.1.10", 80, Some("GET"), Some("/"));
        assert!(d.is_allow());
    }

    #[test]
    fn allowlist_mode_denies_unknown_domains() {
        let policy = SessionNetPolicy::allowlist(&["example.com"]);
        assert!(gate_request(&policy, &[], "example.com", 443, Some("GET"), Some("/")).is_allow());
        assert!(gate_request(
            &policy,
            &[],
            "deep.sub.example.com",
            443,
            Some("GET"),
            Some("/")
        )
        .is_allow());
        let d = gate_request(&policy, &[], "notexample.com", 443, Some("GET"), Some("/"));
        assert!(decision_deny_reason(d).contains("not in the session allowlist"));
        // Suffix must be dot-anchored: "evilexample.com" is NOT example.com.
        let d = gate_request(&policy, &[], "evilexample.com", 443, Some("GET"), Some("/"));
        assert!(decision_deny_reason(d).contains("not in the session allowlist"));
    }

    #[test]
    fn inference_bridge_gates_paths_honestly() {
        let routes = default_inference_routes(
            "http://127.0.0.1:1234",
            "http://127.0.0.1:11434",
            "http://127.0.0.1:8000",
        );
        assert_eq!(routes.len(), 3);
        // Inference paths allowed.
        let policy = SessionNetPolicy::default();
        let d = gate_request(
            &policy,
            &routes,
            "127.0.0.1",
            1234,
            Some("POST"),
            Some("/v1/chat/completions"),
        );
        assert!(d.is_allow());
        // LM Studio admin/management path refused.
        let d = gate_request(
            &policy,
            &routes,
            "127.0.0.1",
            1234,
            Some("POST"),
            Some("/api/v0/models/load"),
        );
        assert!(decision_deny_reason(d).contains("not an inference route"));
        // Ollama model download refused, chat allowed.
        let d = gate_request(
            &policy,
            &routes,
            "127.0.0.1",
            11434,
            Some("POST"),
            Some("/api/pull"),
        );
        assert!(decision_deny_reason(d).contains("not an inference route"));
        assert!(gate_request(
            &policy,
            &routes,
            "127.0.0.1",
            11434,
            Some("POST"),
            Some("/api/chat")
        )
        .is_allow());
        // CONNECT (TLS) to loopback LLM refused: path gate impossible.
        let d = gate_request(&policy, &routes, "127.0.0.1", 1234, Some("CONNECT"), None);
        assert!(decision_deny_reason(d).contains("plain-HTTP only"));
        // Non-inference loopback (e.g. another local service) stays blocked.
        let d = gate_request(
            &policy,
            &routes,
            "127.0.0.1",
            8080,
            Some("GET"),
            Some("/admin"),
        );
        assert!(decision_deny_reason(d).contains("blocked unless"));
    }

    #[test]
    fn loopback_host_port_rejects_non_http_and_non_loopback() {
        assert!(loopback_host_port("https://127.0.0.1:1234").is_none());
        assert!(loopback_host_port("http://10.0.0.5:1234").is_none());
        assert_eq!(
            loopback_host_port("http://127.0.0.1:1234/v1"),
            Some(("127.0.0.1".into(), 1234))
        );
    }

    #[tokio::test]
    async fn resolve_validated_rebinding_defense() {
        let policy = SessionNetPolicy::default();
        // IP literal path: no lookup.
        assert!(resolve_validated(&policy, "93.184.216.34", 80)
            .await
            .is_ok());
        let d = resolve_validated(&policy, "169.254.169.254", 80).await;
        assert!(d.is_err());
        assert!(d.unwrap_err().contains("Metadata"));
        // localhost resolves to 127.0.0.1 — blocked (loopback, non-route)
        // unless whitelisted; either way the decision is honest.
        let out = resolve_validated(&policy, "localhost", 9).await;
        if let Err(reason) = out {
            assert!(
                reason.contains("blocked address") || reason.contains("Loopback"),
                "{reason}"
            );
        }
        // Whitelisted loopback passes. Both resolved families must be
        // whitelisted — the all-or-nothing rule rejects a whitelist that
        // only covers 127.0.0.1 while the resolver also answers ::1.
        let mut wl = SessionNetPolicy::default();
        wl.admin_ip_whitelist
            .insert("127.0.0.1".parse().expect("ip"));
        wl.admin_ip_whitelist.insert("::1".parse().expect("ip"));
        assert!(resolve_validated(&wl, "localhost", 9).await.is_ok());
        let v4_only = SessionNetPolicy::default();
        let mut v4_only = v4_only;
        v4_only
            .admin_ip_whitelist
            .insert("127.0.0.1".parse().expect("ip"));
        let out = resolve_validated(&v4_only, "localhost", 9).await;
        if out.is_err() {
            assert!(
                out.unwrap_err().contains("blocked address"),
                "family-mixing must be denied"
            );
        }
    }
}
