//! M7-04 (ADR-060): the authenticated LOCAL chain proxy.
//!
//! Architecture: browser/REPL -> THIS loopback endpoint (optional token
//! auth) -> upstream provider (direct / HTTP CONNECT / SOCKS5). The
//! session keeps ONE local endpoint for its whole life; live rotation
//! swaps the upstream behind it (the browser never notices). Bytes are
//! counted in both directions for honest per-session accounting.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, RwLock};

/// Where the chain forwards to. Urls are `host:port` (no scheme).
#[derive(Debug, Clone)]
pub enum Upstream {
    /// No provider — dial the target directly (health check baseline).
    Direct,
    /// HTTP(S) CONNECT upstream, optional Basic auth.
    Http {
        url: String,
        auth: Option<(String, String)>,
    },
    /// SOCKS5 (RFC 1928) upstream, optional user/pass auth.
    Socks5 {
        url: String,
        auth: Option<(String, String)>,
    },
}

impl Upstream {
    /// Build from a provider-style spec: `http://host:port`,
    /// `socks5://host:port`, or `direct`.
    #[must_use]
    pub fn parse(spec: &str, username: Option<&str>, password: Option<&str>) -> Option<Self> {
        let auth = username
            .filter(|u| !u.trim().is_empty())
            .map(|u| (u.to_string(), password.unwrap_or("").to_string()));
        let spec = spec.trim();
        if spec.is_empty() || spec == "direct" {
            return Some(Self::Direct);
        }
        if let Some(rest) = spec.strip_prefix("http://") {
            return Some(Self::Http {
                url: rest.to_string(),
                auth,
            });
        }
        if let Some(rest) = spec.strip_prefix("https://") {
            return Some(Self::Http {
                url: rest.to_string(),
                auth,
            });
        }
        if let Some(rest) = spec.strip_prefix("socks5://") {
            return Some(Self::Socks5 {
                url: rest.to_string(),
                auth,
            });
        }
        // Bare host:port = HTTP upstream (the most common BYO form).
        if spec
            .rsplit_once(':')
            .map(|(_, p)| p.parse::<u16>().is_ok())
            .unwrap_or(false)
        {
            return Some(Self::Http {
                url: spec.to_string(),
                auth,
            });
        }
        None
    }
}

/// Honest per-session byte accounting.
#[derive(Debug, Default)]
pub struct ChainStats {
    pub connections: AtomicU64,
    /// Bytes received FROM the client (requests).
    pub bytes_in: AtomicU64,
    /// Bytes sent TO the client (responses).
    pub bytes_out: AtomicU64,
}

impl ChainStats {
    #[must_use]
    pub fn total_bytes(&self) -> u64 {
        self.bytes_in.load(Ordering::Relaxed) + self.bytes_out.load(Ordering::Relaxed)
    }
}

/// Handle the supervisor keeps per session.
pub struct ChainProxyHandle {
    /// `127.0.0.1:<ephemeral>` — Chromium's `--proxy-server` target.
    pub addr: SocketAddr,
    /// Token auth on the local endpoint (`None` = loopback trust, the
    /// browser-launch mode; `Some` = Proxy-Authorization enforced).
    pub token: Option<String>,
    pub stats: Arc<ChainStats>,
    upstream: Arc<RwLock<Upstream>>,
    stop: mpsc::Sender<()>,
}

impl ChainProxyHandle {
    /// M7-04 live rotation: swap the upstream BEHIND the endpoint — the
    /// browser keeps pointing here, no relaunch.
    pub async fn set_upstream(&self, upstream: Upstream) {
        *self.upstream.write().await = upstream;
    }

    #[must_use]
    pub async fn upstream(&self) -> Upstream {
        self.upstream.read().await.clone()
    }

    /// Ask the accept loop to stop; outstanding conns drain.
    pub async fn stop(&self) {
        let _ = self.stop.send(()).await;
    }
}

/// Spawn the authenticated chain proxy on an ephemeral loopback port.
pub async fn spawn_chain_proxy(
    upstream: Upstream,
    token: Option<String>,
) -> std::io::Result<ChainProxyHandle> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (tx, mut rx) = mpsc::channel::<()>(1);
    let stats = Arc::new(ChainStats::default());
    let upstream = Arc::new(RwLock::new(upstream));
    let stats_for_loop = Arc::clone(&stats);
    let upstream_for_loop = Arc::clone(&upstream);
    let token_for_loop = token.clone();
    tokio::spawn(async move {
        let mut live: tokio::task::JoinSet<()> = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                _ = rx.recv() => break,
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, _peer)) => {
                            let stats = Arc::clone(&stats_for_loop);
                            let upstream = Arc::clone(&upstream_for_loop);
                            let token = token_for_loop.clone();
                            live.spawn(async move {
                                let _ = serve_client(stream, upstream, token, stats).await;
                            });
                        }
                        Err(_) => break,
                    }
                }
            }
        }
        live.abort_all();
    });
    Ok(ChainProxyHandle {
        addr,
        token,
        stats,
        upstream,
        stop: tx,
    })
}

/// Basic auth check: `Basic base64(user:pass)` (user = token) or
/// `Bearer <token>`.
fn authorized(header: Option<&str>, token: &Option<String>) -> bool {
    let Some(token) = token else {
        return true; // loopback trust mode
    };
    let Some(header) = header else {
        return false;
    };
    if let Some(b64) = header.strip_prefix("Basic ") {
        let decoded = decode_base64(b64.trim());
        return decoded
            .split_once(':')
            .map(|(u, _)| u == token)
            .unwrap_or(false);
    }
    if let Some(bearer) = header.strip_prefix("Bearer ") {
        return bearer.trim() == token;
    }
    false
}

/// Minimal standard-alphabet base64 decode (no base64 crate here).
fn decode_base64(s: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let s = s.trim_end_matches('=');
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for b in s.bytes() {
        let Some(v) = TABLE.iter().position(|t| *t == b) else {
            continue;
        };
        buf = (buf << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

const CHAIN_TIMEOUT: Duration = Duration::from_secs(15);

async fn serve_client(
    mut client: TcpStream,
    upstream: Arc<RwLock<Upstream>>,
    token: Option<String>,
    stats: Arc<ChainStats>,
) -> std::io::Result<()> {
    // Read the request head (CONNECT or absolute-URI request).
    let mut head = Vec::with_capacity(512);
    let mut byte = [0u8; 1];
    loop {
        let n = client.read(&mut byte).await?;
        if n == 0 {
            return Ok(());
        }
        head.push(byte[0]);
        if head.ends_with(b"\r\n\r\n") {
            break;
        }
        if head.len() > 16 * 1024 {
            return Ok(()); // absurd head — drop
        }
    }
    let head_str = String::from_utf8_lossy(&head);
    let first_line = head_str.lines().next().unwrap_or_default().to_string();
    let auth_header = head_str.lines().find_map(|l| {
        // Case-insensitive NAME, but the VALUE keeps its case (Basic
        // credentials are case-sensitive).
        let colon = l.find(':')?;
        if !l[..colon].eq_ignore_ascii_case("proxy-authorization") {
            return None;
        }
        Some(l[colon + 1..].trim().to_string())
    });
    if !authorized(auth_header.as_deref(), &token) {
        let _ = client
            .write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic\r\nContent-Length: 0\r\n\r\n")
            .await;
        return Ok(());
    }

    if let Some((method, target, _ver)) = parse_first_line(&first_line) {
        if method == "CONNECT" {
            return serve_connect(client, upstream, target, stats).await;
        }
        // Plain HTTP: forward the ORIGINAL head verbatim (absolute-URI
        // form is exactly what HTTP upstreams expect), then tunnel.
        return serve_plain(client, upstream, &head, &first_line, stats).await;
    }
    Ok(())
}

fn parse_first_line(line: &str) -> Option<(String, String, String)> {
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let ver = parts.next().unwrap_or("HTTP/1.1").to_string();
    Some((method, target, ver))
}

/// CONNECT host:port -> dial upstream -> tunnel with byte counting.
async fn serve_connect(
    mut client: TcpStream,
    upstream: Arc<RwLock<Upstream>>,
    target: String,
    stats: Arc<ChainStats>,
) -> std::io::Result<()> {
    let upstream_spec = upstream.read().await.clone();
    let upstream_stream = match dial_via(&upstream_spec, &target).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("lbap-chain: CONNECT {target} via upstream failed: {e}");
            let _ = client
                .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                .await;
            return Ok(());
        }
    };
    stats.connections.fetch_add(1, Ordering::Relaxed);
    let _ = client
        .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
        .await;
    tunnel(client, upstream_stream, stats).await;
    Ok(())
}

/// Plain-HTTP request (absolute-URI form, standard proxy usage): the
/// ORIGINAL head is forwarded VERBATIM (headers intact), then raw
/// tunneling carries any body and the whole response.
async fn serve_plain(
    mut client: TcpStream,
    upstream: Arc<RwLock<Upstream>>,
    head: &[u8],
    first_line: &str,
    stats: Arc<ChainStats>,
) -> std::io::Result<()> {
    let upstream_spec = upstream.read().await.clone();
    // Dial destination comes from the absolute URI (Host header would
    // lie behind a rewriting upstream).
    let Some(host) = absolute_uri_host(first_line) else {
        let _ = client
            .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n")
            .await;
        return Ok(());
    };
    let upstream_stream = match dial_via(&upstream_spec, &host).await {
        Ok(s) => s,
        Err(_) => {
            let _ = client
                .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                .await;
            return Ok(());
        }
    };
    stats.connections.fetch_add(1, Ordering::Relaxed);
    // Push the head into the tunnel first, then move both ends to the
    // byte-counted pipe (the tunnel reads from `client` — but the head
    // came FROM the client, so it flows client->upstream: prepend it by
    // writing upstream side before handing over).
    let (up_r, mut up_w) = tokio::io::split(upstream_stream);
    if up_w.write_all(head).await.is_err() {
        return Ok(());
    }
    let upstream_stream = up_r.unsplit(up_w);
    tunnel(client, upstream_stream, stats).await;
    Ok(())
}

fn absolute_uri_host(first_line: &str) -> Option<String> {
    let (_, target, _) = parse_first_line(first_line)?;
    let rest = target
        .strip_prefix("http://")
        .or_else(|| target.strip_prefix("https://"))?;
    let end = rest.find('/').unwrap_or(rest.len());
    let hostport = &rest[..end];
    if hostport.contains(':') {
        return Some(hostport.to_string());
    }
    None
}

/// Dial `host:port` THROUGH the given upstream.
async fn dial_via(upstream: &Upstream, target: &str) -> std::io::Result<TcpStream> {
    match upstream {
        Upstream::Direct => {
            let (host, port) = split_host_port(target)?;
            let fut = TcpStream::connect((host.as_str(), port));
            tokio::time::timeout(CHAIN_TIMEOUT, fut)
                .await
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "dial timeout"))?
        }
        Upstream::Http { url, auth } => {
            let (host, port) = split_host_port(url)?;
            let fut = TcpStream::connect((host.as_str(), port));
            let mut stream = tokio::time::timeout(CHAIN_TIMEOUT, fut)
                .await
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "dial timeout"))??;
            let mut req = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
            if let Some((u, p)) = auth {
                let cred = encode_basic(u, p);
                req.push_str(&format!("Proxy-Authorization: Basic {cred}\r\n"));
            }
            req.push_str("\r\n");
            tokio::time::timeout(CHAIN_TIMEOUT, stream.write_all(req.as_bytes()))
                .await
                .map_err(|_| {
                    std::io::Error::new(std::io::ErrorKind::TimedOut, "connect write")
                })??;
            let mut buf = Vec::with_capacity(128);
            let mut byte = [0u8; 1];
            loop {
                let n = tokio::time::timeout(CHAIN_TIMEOUT, stream.read(&mut byte))
                    .await
                    .map_err(|_| {
                        std::io::Error::new(std::io::ErrorKind::TimedOut, "connect read")
                    })??;
                if n == 0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "upstream closed",
                    ));
                }
                buf.push(byte[0]);
                if buf.ends_with(b"\r\n\r\n") {
                    break;
                }
                if buf.len() > 8 * 1024 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "upstream head too big",
                    ));
                }
            }
            let head = String::from_utf8_lossy(&buf);
            if !head.starts_with("HTTP/1.1 200") && !head.starts_with("HTTP/1.0 200") {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionRefused,
                    format!(
                        "upstream CONNECT refused: {}",
                        head.lines().next().unwrap_or("")
                    ),
                ));
            }
            Ok(stream)
        }
        Upstream::Socks5 { url, auth } => {
            let (host, port) = split_host_port(url)?;
            let fut = TcpStream::connect((host.as_str(), port));
            let mut stream = tokio::time::timeout(CHAIN_TIMEOUT, fut)
                .await
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "dial timeout"))??;
            // Greeting: offer no-auth (+user/pass when auth present).
            let methods: &[u8] = if auth.is_some() { &[2] } else { &[0, 2] };
            let mut greet = vec![5u8, methods.len() as u8];
            greet.extend_from_slice(methods);
            stream.write_all(&greet).await?;
            let mut resp = [0u8; 2];
            stream.read_exact(&mut resp).await?;
            if resp[0] != 5 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "not socks5",
                ));
            }
            if resp[1] == 2 {
                let Some((u, p)) = auth else {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "upstream demands auth",
                    ));
                };
                let mut req = vec![1u8, u.len() as u8];
                req.extend_from_slice(u.as_bytes());
                req.push(p.len() as u8);
                req.extend_from_slice(p.as_bytes());
                stream.write_all(&req).await?;
                let mut authresp = [0u8; 2];
                stream.read_exact(&mut authresp).await?;
                if authresp[1] != 0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "upstream auth failed",
                    ));
                }
            } else if resp[1] != 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "no acceptable auth method",
                ));
            }
            // CONNECT <target> (domain-name form).
            let (thost, tport) = split_host_port(target)?;
            let mut req = vec![5u8, 1u8, 0u8, 3u8, thost.len() as u8];
            req.extend_from_slice(thost.as_bytes());
            req.extend_from_slice(&(tport).to_be_bytes());
            stream.write_all(&req).await?;
            let mut head = [0u8; 4];
            stream.read_exact(&mut head).await?;
            if head[1] != 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionRefused,
                    "socks5 connect failed",
                ));
            }
            // Skip bound address: ATYP + addr + port.
            let skip = match head[3] {
                1 => 4 + 2,
                3 => {
                    let mut len = [0u8; 1];
                    stream.read_exact(&mut len).await?;
                    usize::from(len[0]) + 2
                }
                4 => 16 + 2,
                other => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("bad atyp {other}"),
                    ))
                }
            };
            let mut discard = vec![0u8; skip];
            stream.read_exact(&mut discard).await?;
            Ok(stream)
        }
    }
}

fn split_host_port(s: &str) -> std::io::Result<(String, u16)> {
    s.rsplit_once(':')
        .and_then(|(h, p)| {
            p.parse::<u16>()
                .ok()
                .map(|p| (h.trim_matches('[').trim_matches(']').to_string(), p))
        })
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "host:port required"))
}

fn encode_basic(user: &str, pass: &str) -> String {
    let raw = format!("{user}:{pass}");
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes = raw.as_bytes();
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
    out
}

/// Bidirectional pipe with byte accounting.
async fn tunnel(a: TcpStream, b: TcpStream, stats: Arc<ChainStats>) {
    let (mut a_r, mut a_w) = tokio::io::split(a);
    let (mut b_r, mut b_w) = tokio::io::split(b);
    let stats_in = Arc::clone(&stats);
    let stats_out = Arc::clone(&stats);
    let up = tokio::spawn(async move {
        let mut buf = [0u8; 8192];
        loop {
            match a_r.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    stats_in.bytes_in.fetch_add(n as u64, Ordering::Relaxed);
                    if b_w.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            }
        }
        let _ = b_w.shutdown().await;
    });
    let down = tokio::spawn(async move {
        let mut buf = [0u8; 8192];
        loop {
            match b_r.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    stats_out.bytes_out.fetch_add(n as u64, Ordering::Relaxed);
                    if a_w.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            }
        }
        let _ = a_w.shutdown().await;
    });
    let _ = tokio::join!(up, down);
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::copy_bidirectional;

    /// A real TCP echo target (the "internet").
    async fn spawn_echo_server() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let (mut r, mut w) = tokio::io::split(sock);
                    let _ = tokio::io::copy(&mut r, &mut w).await;
                });
            }
        });
        port
    }

    /// A real HTTP CONNECT upstream: replies 200 then blind-pipes to the
    /// actual target — the classic proxy behavior under test.
    async fn spawn_http_connect_upstream() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    loop {
                        if sock.read(&mut byte).await.unwrap_or(0) == 0 {
                            return;
                        }
                        head.push(byte[0]);
                        if head.ends_with(b"\r\n\r\n") {
                            break;
                        }
                    }
                    let head_str = String::from_utf8_lossy(&head).to_string();
                    let first = head_str.lines().next().unwrap_or("").to_string();
                    let mut parts = first.split_whitespace();
                    let _method = parts.next();
                    let target = parts.next().unwrap_or("").to_string();
                    let _ = sock
                        .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                        .await;
                    let Ok(mut target_stream) = dial_host(&target).await else {
                        return;
                    };
                    let _ = copy_bidirectional(&mut sock, &mut target_stream).await;
                });
            }
        });
        port
    }

    async fn dial_host(target: &str) -> std::io::Result<TcpStream> {
        let (host, port) = split_host_port(target)?;
        TcpStream::connect((host.as_str(), port)).await
    }

    /// A minimal RFC 1928 SOCKS5 upstream (no-auth) that dials targets.
    async fn spawn_socks5_upstream() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut greet = [0u8; 2];
                    if sock.read_exact(&mut greet).await.is_err() {
                        return;
                    }
                    // Consume the METHOD list before replying (the
                    // greeting is ver + count + count bytes).
                    let mut methods = vec![0u8; greet[1] as usize];
                    if sock.read_exact(&mut methods).await.is_err() {
                        return;
                    }
                    let _ = sock.write_all(&[5, 0]).await;
                    let mut head = [0u8; 4];
                    if sock.read_exact(&mut head).await.is_err() {
                        return;
                    }
                    let target = match head[3] {
                        3 => {
                            let mut len = [0u8; 1];
                            let _ = sock.read_exact(&mut len).await;
                            let mut host = vec![0u8; len[0] as usize];
                            let _ = sock.read_exact(&mut host).await;
                            let mut portb = [0u8; 2];
                            let _ = sock.read_exact(&mut portb).await;
                            format!(
                                "{}:{}",
                                String::from_utf8_lossy(&host),
                                u16::from_be_bytes(portb)
                            )
                        }
                        _ => return,
                    };
                    // Reply: success + dummy bind addr (ATYP 4, 16 zero bytes).
                    let mut reply = vec![5u8, 0, 0, 4];
                    reply.extend_from_slice(&[0u8; 16]);
                    reply.extend_from_slice(&[0u8; 2]);
                    let _ = sock.write_all(&reply).await;
                    let Ok(mut target_stream) = dial_host(&target).await else {
                        return;
                    };
                    let _ = copy_bidirectional(&mut sock, &mut target_stream).await;
                });
            }
        });
        port
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn chain_forwards_connect_with_token_auth_and_counts_bytes() {
        let echo_port = spawn_echo_server().await;
        let upstream_port = spawn_http_connect_upstream().await;
        let chain = spawn_chain_proxy(
            Upstream::Http {
                url: format!("127.0.0.1:{upstream_port}"),
                auth: None,
            },
            Some("tok-1".into()),
        )
        .await
        .expect("spawn");

        // UNAUTHORIZED: 407, no tunnel.
        let mut probe = TcpStream::connect(chain.addr).await.expect("dial");
        probe
            .write_all(b"CONNECT 127.0.0.1:1 HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .expect("write");
        let mut reply = vec![0u8; 64];
        let n = probe.read(&mut reply).await.expect("read");
        assert!(String::from_utf8_lossy(&reply[..n]).starts_with("HTTP/1.1 407"));

        // AUTHORIZED: Basic <token>: — tunnel works end to end.
        let mut client = TcpStream::connect(chain.addr).await.expect("dial");
        let cred = encode_basic("tok-1", "x");
        client
            .write_all(
                format!(
                    "CONNECT 127.0.0.1:{echo_port} HTTP/1.1\r\nHost: x\r\nProxy-Authorization: Basic {cred}\r\n\r\n"
                )
                .as_bytes(),
            )
            .await
            .expect("write");
        let mut reply = vec![0u8; 64];
        let n = client.read(&mut reply).await.expect("read");
        let reply_str = String::from_utf8_lossy(&reply[..n]).to_string();
        assert!(
            reply_str.starts_with("HTTP/1.1 200"),
            "authorized tunnel rejected: {reply_str:?}"
        );

        client.write_all(b"ping").await.expect("payload");
        let mut echoed = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(3), client.read_to_end(&mut echoed)).await;
        assert_eq!(echoed, b"ping", "payload round-trips through the chain");

        assert!(chain.stats.total_bytes() > 0, "bytes counted honestly");
        assert!(chain.stats.connections.load(Ordering::Relaxed) >= 1);
        chain.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn chain_rotates_the_upstream_behind_one_endpoint() {
        let echo_port = spawn_echo_server().await;
        let upstream_a = spawn_http_connect_upstream().await;
        let upstream_b = spawn_http_connect_upstream().await;
        let chain = spawn_chain_proxy(
            Upstream::Http {
                url: format!("127.0.0.1:{upstream_a}"),
                auth: None,
            },
            None,
        )
        .await
        .expect("spawn");

        // First connection goes through upstream A.
        async fn tunnel_once(chain: &ChainProxyHandle, echo_port: u16) -> Vec<u8> {
            let mut client = TcpStream::connect(chain.addr).await.expect("dial");
            client
                .write_all(
                    format!("CONNECT 127.0.0.1:{echo_port} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes(),
                )
                .await
                .expect("write");
            let mut reply = vec![0u8; 64];
            let _ = client.read(&mut reply).await;
            client.write_all(b"hello").await.expect("payload");
            let mut echoed = Vec::new();
            let _ =
                tokio::time::timeout(Duration::from_secs(3), client.read_to_end(&mut echoed)).await;
            echoed
        }
        assert_eq!(tunnel_once(&chain, echo_port).await, b"hello");

        // LIVE rotation — same endpoint, new upstream.
        chain
            .set_upstream(Upstream::Http {
                url: format!("127.0.0.1:{upstream_b}"),
                auth: None,
            })
            .await;
        assert_eq!(tunnel_once(&chain, echo_port).await, b"hello");
        let Upstream::Http { url, .. } = chain.upstream().await else {
            panic!("expected http upstream");
        };
        assert_eq!(url, format!("127.0.0.1:{upstream_b}"), "upstream swapped");
        chain.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn chain_dials_through_a_real_socks5_upstream() {
        let echo_port = spawn_echo_server().await;
        let socks_port = spawn_socks5_upstream().await;
        let chain = spawn_chain_proxy(
            Upstream::Socks5 {
                url: format!("127.0.0.1:{socks_port}"),
                auth: None,
            },
            None,
        )
        .await
        .expect("spawn");
        let mut client = TcpStream::connect(chain.addr).await.expect("dial");
        client
            .write_all(
                format!("CONNECT 127.0.0.1:{echo_port} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes(),
            )
            .await
            .expect("write");
        let mut reply = vec![0u8; 64];
        let n = client.read(&mut reply).await.expect("read");
        let reply_str = String::from_utf8_lossy(&reply[..n]).to_string();
        assert!(
            reply_str.starts_with("HTTP/1.1 200"),
            "socks5 chain rejected: {reply_str:?}"
        );
        client.write_all(b"pong").await.expect("payload");
        let mut echoed = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(3), client.read_to_end(&mut echoed)).await;
        assert_eq!(echoed, b"pong", "socks5 upstream dialed + tunneled");
        chain.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn upstream_parse_understands_every_spec_shape() {
        assert!(matches!(
            Upstream::parse("direct", None, None),
            Some(Upstream::Direct)
        ));
        assert!(matches!(
            Upstream::parse("http://10.0.0.1:8080", None, None),
            Some(Upstream::Http { .. })
        ));
        assert!(matches!(
            Upstream::parse("socks5://10.0.0.1:1080", Some("u"), Some("p")),
            Some(Upstream::Socks5 { auth: Some(_), .. })
        ));
        assert!(matches!(
            Upstream::parse("10.0.0.1:8080", None, None),
            Some(Upstream::Http { .. })
        ));
        assert!(Upstream::parse("not-a-spec", None, None).is_none());
    }
}
