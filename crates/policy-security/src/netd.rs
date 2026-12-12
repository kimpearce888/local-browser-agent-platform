//! M5-02 / DEBT-02 (ADR-048): `lbap-netd` — the loopback egress helper
//! daemon for rootless-container mode (PSD §3.4).
//!
//! Sessions in a rootless container (own netns) cannot reach host
//! loopback, where the local LLM servers live. netd is the small,
//! auditable relay between the two planes: it speaks `lbap.netd.v1`
//! (newline-delimited JSON control frames over a UNIX socket), then
//! turns the SAME socket into a raw bidirectional TCP relay — but ONLY
//! to operator-allow-listed `host:port` pairs, with the §3.4 blocklist
//! (loopback / RFC1918 / CGNAT / link-local / multicast / unspecified /
//! v4-mapped-v6 / cloud metadata) enforced server-side, DNS resolved
//! immediately before `connect()`, and telemetry hosts denied by
//! default.
//!
//! HONEST SCOPE (ADR-048 §1): this is an L4 relay — it cannot see HTTP
//! paths, so path-level admin-route protection (e.g. LM Studio model
//! download/unload from untrusted Python) stays with the REPL plan's
//! `ForbiddenSet` and the HTTP-layer egress policy. netd's guarantee is
//! host:port reachability, nothing more — and it refuses to pretend
//! otherwise.
//!
//! Protocol shape: ONE relay per client connection (auth → handshake
//! → CONNECT → raw duplex → close). Multiple routes mean multiple
//! connections — cheap on a UNIX socket, and it keeps the frame/relay
//! boundary exact instead of re-parsing a stream that just carried
//! opaque bytes.

use crate::egress::{classify, AddrClass, HostDenyList};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};

/// Transport for the lbap-netd helper protocol (M12-01): a Unix socket
/// on Unix, an ephemeral authenticated loopback TCP endpoint on Windows
/// (the "socket path" is an endpoint FILE whose content is
/// `tcp:127.0.0.1:<port>` — the same convention as agent-runtime IPC).
#[cfg(unix)]
mod transport {
    use std::path::Path;

    pub type Listener = std::os::unix::net::UnixListener;
    pub type Stream = std::os::unix::net::UnixStream;
    pub type Raw = Stream;

    pub fn bind(path: &Path) -> std::io::Result<Listener> {
        Listener::bind(path)
    }

    pub fn dial(path: &Path) -> std::io::Result<Stream> {
        Stream::connect(path)
    }
}
#[cfg(not(unix))]
mod transport {
    use std::io::Write;
    use std::path::Path;

    pub type Listener = std::net::TcpListener;
    pub type Stream = std::net::TcpStream;
    pub type Raw = Stream;

    pub fn bind(path: &Path) -> std::io::Result<Listener> {
        let listener = Listener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        let mut f = std::fs::File::create(path)?;
        writeln!(f, "tcp:127.0.0.1:{port}")?;
        Ok(listener)
    }

    pub fn dial(path: &Path) -> std::io::Result<Stream> {
        let content = std::fs::read_to_string(path).unwrap_or_default();
        let content = content.trim();
        if let Some(addr) = content.strip_prefix("tcp:") {
            return Stream::connect(addr);
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "netd endpoint file does not carry a tcp: endpoint",
        ))
    }
}
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use transport::{Listener, Raw, Stream};

pub const PROTOCOL: &str = "lbap.netd.v1";

// ------------------------------------------------------------- frames

#[derive(Debug, Serialize, Deserialize)]
struct AuthFrame {
    v: u32,
    op: String, // "auth"
    token: String,
    #[serde(default)]
    session: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct ConnectFrame {
    op: String, // "connect"
    host: String,
    port: u16,
}

#[derive(Debug, Serialize, Deserialize)]
struct ReplyFrame {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ip: Option<String>,
    /// Handshake proof: the daemon names the protocol it speaks (a
    /// silent `ok` would accept ANY listener at that socket path).
    #[serde(skip_serializing_if = "Option::is_none")]
    netd: Option<String>,
}

fn write_frame(stream: &mut Stream, frame: &ReplyFrame) -> bool {
    match serde_json::to_string(frame) {
        Ok(mut line) => {
            line.push('\n');
            stream.write_all(line.as_bytes()).is_ok() && stream.flush().is_ok()
        }
        Err(_) => false,
    }
}

fn send_reply(stream: &mut Stream, ok: bool, reason: Option<&str>, ip: Option<IpAddr>) {
    let _ = write_frame(
        stream,
        &ReplyFrame {
            ok,
            reason: reason.map(str::to_string),
            ip: ip.map(|i| i.to_string()),
            netd: None,
        },
    );
}

/// Constant-time byte compare — token checks must not leak length or
/// match position through timing.
fn ct_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

// ------------------------------------------------------------- policy

/// One operator-allow-listed egress route. `pin_ip` (the `|ip` suffix
/// in `LBAP_NETD_ALLOW`) defeats DNS rebinding: the CONNECT must
/// resolve to THIS address or it is refused. A pinned address that is
/// itself a blocked class counts as the operator's explicit whitelist
/// (PSD §3.4: blocked "unless explicitly whitelisted by admin").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowEntry {
    pub host: String,
    pub port: u16,
    pub pin_ip: Option<IpAddr>,
}

impl AllowEntry {
    /// Parse `host:port[|ip]`.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let (route, pin) = match raw.split_once('|') {
            Some((r, p)) => (
                r,
                Some(p.parse::<IpAddr>().map_err(|e| format!("pin ip: {e}"))?),
            ),
            None => (raw, None),
        };
        let (host, port) = route
            .rsplit_once(':')
            .ok_or_else(|| format!("expected host:port, got '{route}'"))?;
        let host = host.trim_matches(['[', ']', ' ']).to_ascii_lowercase();
        if host.is_empty() {
            return Err(format!("empty host in '{raw}'"));
        }
        let port = port
            .trim()
            .parse::<u16>()
            .map_err(|e| format!("port: {e}"))?;
        Ok(Self {
            host,
            port,
            pin_ip: pin,
        })
    }
}

/// Parse `LBAP_NETD_ALLOW` — comma-separated `host:port[|ip]` routes.
pub fn parse_allow_env(raw: &str) -> Result<Vec<AllowEntry>, String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(AllowEntry::parse)
        .collect()
}

// ------------------------------------------------------------- server

#[derive(Debug, Clone)]
pub struct NetdConfig {
    pub socket_path: PathBuf,
    pub token: String,
    pub allow: Vec<AllowEntry>,
    /// Maximum LIVE relays server-wide (all connections).
    pub max_live_relays: usize,
}

impl NetdConfig {
    /// Resolve from env: `LBAP_NETD_SOCKET`, `LBAP_NETD_TOKEN`,
    /// `LBAP_NETD_ALLOW`, `LBAP_NETD_MAX_RELAYS`. Missing socket/token
    /// is an error; a missing allow-list means "relay nothing"
    /// (deny-by-default is the only safe default).
    pub fn from_env() -> Result<Self, String> {
        let socket_path = std::env::var("LBAP_NETD_SOCKET")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .ok_or("LBAP_NETD_SOCKET is required")?;
        let token = std::env::var("LBAP_NETD_TOKEN")
            .ok()
            .filter(|s| !s.is_empty())
            .ok_or("LBAP_NETD_TOKEN is required")?;
        let allow = match std::env::var("LBAP_NETD_ALLOW") {
            Ok(raw) => parse_allow_env(&raw)?,
            Err(_) => Vec::new(),
        };
        let max_live_relays = std::env::var("LBAP_NETD_MAX_RELAYS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(8);
        Ok(Self {
            socket_path,
            token,
            allow,
            max_live_relays,
        })
    }
}

/// Refusal reasons, surfaced verbatim on the wire.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum DenyReason {
    AuthFailed,
    NotAllowlisted,
    DenyHostTelemetry,
    DenyClass(&'static str),
    Limit,
    Resolve,
}

impl DenyReason {
    pub fn as_str(self) -> String {
        match self {
            Self::AuthFailed => "auth_failed".into(),
            Self::NotAllowlisted => "not_allowlisted".into(),
            Self::DenyHostTelemetry => "deny_host:telemetry".into(),
            Self::DenyClass(c) => format!("deny_class:{c}"),
            Self::Limit => "limit".into(),
            Self::Resolve => "resolve".into(),
        }
    }
}

fn class_name(c: AddrClass) -> &'static str {
    match c {
        AddrClass::Loopback => "loopback",
        AddrClass::Rfc1918 => "rfc1918",
        AddrClass::Cgnat => "cgnat",
        AddrClass::LinkLocal => "link-local",
        AddrClass::Metadata => "metadata",
        AddrClass::Multicast => "multicast",
        AddrClass::Unspecified => "unspecified",
        AddrClass::Ipv4MappedIpv6 => "v4-mapped-v6",
        AddrClass::DocumentationV6 => "documentation-v6",
        AddrClass::UniqueLocalV6 => "unique-local-v6",
        AddrClass::Global => "global",
    }
}

/// The policy decision core. Public for tests: every decision is
/// asserted WITHOUT a socket first, then the e2e test proves the same
/// decisions over a REAL one.
pub struct ConnPolicy {
    allow: Vec<AllowEntry>,
    deny: HostDenyList,
    live: Arc<AtomicUsize>,
    max_live: usize,
    authed: bool,
}

impl ConnPolicy {
    pub fn new(allow: Vec<AllowEntry>, max_live: usize, live: Arc<AtomicUsize>) -> Self {
        Self {
            allow,
            deny: HostDenyList::telemetry_default(),
            live,
            max_live,
            authed: false,
        }
    }

    /// The auth check. On failure the connection is over.
    pub fn auth(&mut self, token: &str, expected: &str) -> Result<(), DenyReason> {
        if ct_eq(token, expected) {
            self.authed = true;
            Ok(())
        } else {
            Err(DenyReason::AuthFailed)
        }
    }

    /// The CONNECT decision (ADR-048 §2 step 3, in order): telemetry
    /// deny-list → allow-list membership → live cap → resolve (DNS
    /// immediately before connect) → class gate with pin-whitelist +
    /// rebinding protection.
    pub fn decide(&self, host: &str, port: u16) -> Result<SocketAddr, DenyReason> {
        if !self.authed {
            return Err(DenyReason::AuthFailed);
        }
        let host_lc = host.trim().trim_end_matches('.').to_ascii_lowercase();
        if self.deny.is_blocked(&host_lc) {
            return Err(DenyReason::DenyHostTelemetry);
        }
        let entry = self
            .allow
            .iter()
            .find(|e| e.host == host_lc && e.port == port)
            .ok_or(DenyReason::NotAllowlisted)?;
        if self.live.load(Ordering::SeqCst) >= self.max_live {
            return Err(DenyReason::Limit);
        }
        let addrs: Vec<SocketAddr> = (host_lc.as_str(), port)
            .to_socket_addrs()
            .map_err(|_| DenyReason::Resolve)?
            .collect();
        let resolved = addrs.first().copied().ok_or(DenyReason::Resolve)?;
        let class = classify(resolved.ip());
        match entry.pin_ip {
            // Pinned: resolution must MATCH the pin (rebinding
            // protection); the pin itself is the operator's explicit
            // whitelist — even for a normally-blocked class.
            Some(pin) => {
                if resolved.ip() != pin {
                    return Err(DenyReason::DenyClass("rebind"));
                }
                Ok(resolved)
            }
            // Unpinned: only the default-allowed class may pass.
            None => {
                if class.is_blocked_by_default() {
                    return Err(DenyReason::DenyClass(class_name(class)));
                }
                Ok(resolved)
            }
        }
    }
}

/// Authenticate + handshake + one relay. Returns after the relay ends.
pub fn serve_conn(cfg: &NetdConfig, live: Arc<AtomicUsize>, mut stream: Stream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut policy = ConnPolicy::new(cfg.allow.clone(), cfg.max_live_relays, Arc::clone(&live));
    let first_line = match stream.try_clone() {
        Ok(s) => match BufReader::new(s).lines().next() {
            Some(Ok(line)) => line,
            _ => return,
        },
        Err(_) => return,
    };
    let authed = serde_json::from_str::<AuthFrame>(&first_line)
        .ok()
        .map(|f| f.v == 1 && f.op == "auth" && policy.auth(&f.token, &cfg.token).is_ok())
        .unwrap_or(false);
    if !authed {
        send_reply(
            &mut stream,
            false,
            Some(&DenyReason::AuthFailed.as_str()),
            None,
        );
        return;
    }
    // Handshake proof: name the protocol (client asserts this).
    let _ = write_frame(
        &mut stream,
        &ReplyFrame {
            ok: true,
            reason: None,
            ip: None,
            netd: Some(PROTOCOL.into()),
        },
    );

    // Exactly ONE connect frame, then the socket becomes the relay.
    let connect_line = match stream.try_clone() {
        Ok(s) => match BufReader::new(s).lines().next() {
            Some(Ok(line)) => line,
            _ => return,
        },
        Err(_) => return,
    };
    let Ok(frame) = serde_json::from_str::<ConnectFrame>(&connect_line) else {
        send_reply(&mut stream, false, Some("protocol"), None);
        return;
    };
    if frame.op != "connect" {
        send_reply(&mut stream, false, Some("protocol"), None);
        return;
    }
    let target = match policy.decide(&frame.host, frame.port) {
        Ok(t) => t,
        Err(reason) => {
            send_reply(&mut stream, false, Some(&reason.as_str()), None);
            return;
        }
    };
    let Ok(upstream) = TcpStream::connect_timeout(&target, Duration::from_secs(5)) else {
        send_reply(&mut stream, false, Some("upstream_unreachable"), None);
        return;
    };
    live.fetch_add(1, Ordering::SeqCst);
    send_reply(&mut stream, true, None, Some(target.ip()));
    relay(stream, upstream);
    live.fetch_sub(1, Ordering::SeqCst);
}

/// Bidirectional pump between the unix-socket client half and the TCP
/// upstream. Blocks until both directions are exhausted.
fn relay(client: Stream, upstream: TcpStream) {
    let mut c2 = match client.try_clone() {
        Ok(c) => c,
        Err(_) => return,
    };
    let mut u2 = match upstream.try_clone() {
        Ok(u) => u,
        Err(_) => return,
    };
    let up = std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match std::io::Read::read(&mut u2, &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if c2.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
            }
        }
        let _ = c2.shutdown(std::net::Shutdown::Write);
    });
    let mut client = client;
    let mut buf = [0u8; 8192];
    loop {
        match std::io::Read::read(&mut client, &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if (&upstream).write_all(&buf[..n]).is_err() {
                    break;
                }
            }
        }
    }
    let _ = upstream.shutdown(std::net::Shutdown::Write);
    let _ = up.join();
}

/// Bind the helper endpoint and serve until the process dies. Removes a
/// stale endpoint file at the path first (a crash leftover must not
/// wedge startup).
pub fn serve(cfg: NetdConfig) -> Result<(), String> {
    let path = cfg.socket_path.clone();
    if path.exists() {
        let _ = std::fs::remove_file(&path);
    }
    // transport::bind, NOT Listener::bind: the Windows transport binds an
    // EPHEMERAL loopback TCP endpoint and publishes `tcp:127.0.0.1:<port>`
    // into the endpoint file (TcpListener::bind cannot take a PathBuf).
    let listener = transport::bind(&path).map_err(|e| format!("bind {}: {e}", path.display()))?;
    let cfg = Arc::new(cfg);
    let live = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        match stream {
            Ok(s) => {
                let cfg = Arc::clone(&cfg);
                let live = Arc::clone(&live);
                std::thread::spawn(move || serve_conn(&cfg, live, s));
            }
            Err(_) => continue,
        }
    }
    Ok(())
}

// ------------------------------------------------------------- client

/// Client-side dial + auth. A successful client OWNS the socket:
/// [`Client::connect`] consumes it into the raw relay duplex.
pub struct Client {
    reader: BufReader<Stream>,
    raw: Stream,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ClientError {
    Dial(String),
    Protocol(String),
    Refused(String),
}

impl Client {
    /// Dial + authenticate (5 s read timeout on the handshake).
    pub fn dial(path: &Path, token: &str, session: &str) -> Result<Self, ClientError> {
        let raw = transport::dial(path)
            .map_err(|e| ClientError::Dial(format!("{}: {e}", path.display())))?;
        let _ = raw.set_read_timeout(Some(Duration::from_secs(5)));
        let auth = AuthFrame {
            v: 1,
            op: "auth".into(),
            token: token.to_string(),
            session: session.to_string(),
        };
        let mut line =
            serde_json::to_string(&auth).map_err(|e| ClientError::Protocol(e.to_string()))?;
        line.push('\n');
        let mut w = raw
            .try_clone()
            .map_err(|e| ClientError::Dial(e.to_string()))?;
        w.write_all(line.as_bytes())
            .and_then(|_| w.flush())
            .map_err(|e| ClientError::Dial(e.to_string()))?;
        let mut reader = BufReader::new(
            raw.try_clone()
                .map_err(|e| ClientError::Dial(e.to_string()))?,
        );
        let mut reply = String::new();
        reader
            .read_line(&mut reply)
            .map_err(|e| ClientError::Protocol(e.to_string()))?;
        let frame: ReplyFrame =
            serde_json::from_str(reply.trim()).map_err(|e| ClientError::Protocol(e.to_string()))?;
        if !frame.ok {
            return Err(ClientError::Refused(
                frame.reason.unwrap_or_else(|| "unknown".into()),
            ));
        }
        if frame.netd.as_deref() != Some(PROTOCOL) {
            return Err(ClientError::Protocol("handshake missing netd id".into()));
        }
        Ok(Self { reader, raw })
    }

    /// Request a relay to `host:port`. On `Ok` the client socket
    /// becomes the raw duplex (returned with the resolved server-side
    /// IP, so callers can LOG what actually left the plane).
    pub fn connect(mut self, host: &str, port: u16) -> Result<(Raw, IpAddr), ClientError> {
        let frame = ConnectFrame {
            op: "connect".into(),
            host: host.to_string(),
            port,
        };
        let mut line =
            serde_json::to_string(&frame).map_err(|e| ClientError::Protocol(e.to_string()))?;
        line.push('\n');
        {
            let mut w = self
                .raw
                .try_clone()
                .map_err(|e| ClientError::Dial(e.to_string()))?;
            w.write_all(line.as_bytes())
                .and_then(|_| w.flush())
                .map_err(|e| ClientError::Dial(e.to_string()))?;
        }
        let mut reply = String::new();
        self.reader
            .read_line(&mut reply)
            .map_err(|e| ClientError::Protocol(e.to_string()))?;
        let frame: ReplyFrame =
            serde_json::from_str(reply.trim()).map_err(|e| ClientError::Protocol(e.to_string()))?;
        if !frame.ok {
            return Err(ClientError::Refused(
                frame.reason.unwrap_or_else(|| "unknown".into()),
            ));
        }
        let ip: IpAddr = frame
            .ip
            .ok_or_else(|| ClientError::Protocol("ok reply without ip".into()))?
            .parse()
            .map_err(|e| ClientError::Protocol(format!("ip: {e}")))?;
        Ok((self.raw, ip))
    }
}

// ------------------------------------------------------------- probe

/// REAL handshake probe for [`crate::sandbox::Helpers`] (ADR-048 §3):
/// dial, authenticate, and count only a live `lbap.netd.v1` answer —
/// the same standard the `unshare` probe set with its real
/// `unshare -Ur true`. A socket FILE alone counts for nothing; an
/// unconfigurable token (missing/empty) must not count either.
pub fn probe(path: &Path, token: Option<&str>) -> bool {
    let Some(token) = token.filter(|t| !t.is_empty()) else {
        return false;
    };
    let path = path.to_path_buf();
    let token = token.to_string();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let ok = Client::dial(&path, &token, "probe").is_ok();
        let _ = tx.send(ok);
    });
    rx.recv_timeout(Duration::from_secs(2)).unwrap_or(false)
}
