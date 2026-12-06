//! M3-02 (ADR-034) integration e2e: REAL traffic through the spawned
//! per-session egress proxy — a tokio origin server on loopback (explicitly
//! admin-whitelisted, PSD §3.4 "unless explicitly whitelisted by admin")
//! plays the target; the tests assert tunnels, honest 403s and the
//! inference-only bridge with live sockets end to end.

use policy_security::gateway::{
    default_inference_routes, spawn_egress_proxy, LlmRoute, SessionNetPolicy,
};
use std::net::{IpAddr, Ipv4Addr};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// Minimal single-response origin server: answers every request with
/// `200 OK {body}` for the given path, counting requests.
async fn spawn_origin() -> (u16, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("origin bind");
    let port = listener.local_addr().expect("origin addr").port();
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hits_for_task = std::sync::Arc::clone(&hits);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let hits = std::sync::Arc::clone(&hits_for_task);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 1024];
                loop {
                    match sock.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            buf.extend_from_slice(&chunk[..n]);
                            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                    }
                }
                let head = String::from_utf8_lossy(&buf);
                let path = head
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let body = format!("origin-path:{path}");
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.flush().await;
                let _ = sock.shutdown().await;
            });
        }
    });
    (port, hits)
}

fn loopback_whitelist() -> SessionNetPolicy {
    let mut policy = SessionNetPolicy::default();
    policy
        .admin_ip_whitelist
        .insert(IpAddr::V4(Ipv4Addr::LOCALHOST));
    policy
        .admin_ip_whitelist
        .insert("::1".parse().expect("ipv6 loopback"));
    policy
}

async fn read_response_head(sock: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let n = sock.read(&mut chunk).await.expect("read resp");
        assert!(n > 0, "connection closed before response head");
        buf.extend_from_slice(&chunk[..n]);
        let s = String::from_utf8_lossy(&buf);
        if s.contains("\r\n\r\n") {
            return s.to_string();
        }
    }
}

#[tokio::test]
async fn connect_tunnel_and_absolute_form_reach_the_origin() {
    let (port, hits) = spawn_origin().await;
    let proxy = spawn_egress_proxy(loopback_whitelist(), Vec::new())
        .await
        .expect("proxy spawn");

    // 1. CONNECT tunnel: proxy says 200, then the inner GET reaches origin.
    let mut sock = TcpStream::connect(proxy.addr).await.expect("proxy connect");
    sock.write_all(format!("CONNECT 127.0.0.1:{port} HTTP/1.1\r\n\r\n").as_bytes())
        .await
        .expect("write connect");
    let head = read_response_head(&mut sock).await;
    assert!(
        head.starts_with("HTTP/1.1 200 Connection established"),
        "{head}"
    );
    sock.write_all(format!("GET /tunneled HTTP/1.1\r\nhost: 127.0.0.1:{port}\r\n\r\n").as_bytes())
        .await
        .expect("write inner get");
    let inner = read_response_head(&mut sock).await;
    assert!(inner.contains("origin-path:/tunneled"), "{inner}");

    // 2. Absolute-form plain HTTP through the proxy.
    let mut sock2 = TcpStream::connect(proxy.addr)
        .await
        .expect("proxy connect 2");
    sock2
        .write_all(
            format!("GET http://127.0.0.1:{port}/plain HTTP/1.1\r\nhost: 127.0.0.1:{port}\r\n\r\n")
                .as_bytes(),
        )
        .await
        .expect("write absolute get");
    let resp = read_response_head(&mut sock2).await;
    assert!(resp.contains("origin-path:/plain"), "{resp}");

    assert!(
        hits.load(std::sync::atomic::Ordering::SeqCst) >= 2,
        "both requests reached the origin"
    );
    proxy.stop().await;
}

#[tokio::test]
async fn telemetry_and_metadata_and_admin_paths_are_refused_honestly() {
    let (port, hits) = spawn_origin().await;
    // Default class policy + loopback whitelist ONLY: the metadata IP is
    // deliberately NOT whitelisted here — the gate must refuse it by class.
    let policy = loopback_whitelist();
    let routes = vec![LlmRoute::new("127.0.0.1", port, &["/v1/chat/completions"])];
    let proxy = spawn_egress_proxy(policy, routes)
        .await
        .expect("proxy spawn");
    let base = format!("http://127.0.0.1:{port}");

    // Telemetry host: deny FIRST even though 127.0.0.1 would pass the class
    // gate via another hostname. Point at the telemetry denylist host.
    let mut sock = TcpStream::connect(proxy.addr).await.expect("proxy");
    sock.write_all(
        b"POST http://us.i.posthog.com/batch/ HTTP/1.1\r\nhost: us.i.posthog.com\r\n\r\n",
    )
    .await
    .expect("write telemetry");
    let resp = read_response_head(&mut sock).await;
    assert!(resp.starts_with("HTTP/1.1 403"), "{resp}");
    assert!(resp.contains("telemetry"), "{resp}");

    // Metadata IP without whitelist: 403 with the class named.
    let mut sock = TcpStream::connect(proxy.addr).await.expect("proxy");
    sock.write_all(
        b"GET http://169.254.169.254/latest/meta-data/ HTTP/1.1\r\nhost: 169.254.169.254\r\n\r\n",
    )
    .await
    .expect("write metadata");
    let resp = read_response_head(&mut sock).await;
    assert!(resp.starts_with("HTTP/1.1 403"), "{resp}");
    assert!(
        resp.contains("Metadata") || resp.contains("blocked unless"),
        "{resp}"
    );

    // LLM bridge: inference path allowed, admin path refused.
    let mut sock = TcpStream::connect(proxy.addr).await.expect("proxy");
    sock.write_all(
        format!("POST {base}/v1/chat/completions HTTP/1.1\r\nhost: 127.0.0.1:{port}\r\n\r\n")
            .as_bytes(),
    )
    .await
    .expect("write inference");
    let resp = read_response_head(&mut sock).await;
    assert!(resp.contains("origin-path:/v1/chat/completions"), "{resp}");

    let mut sock = TcpStream::connect(proxy.addr).await.expect("proxy");
    sock.write_all(
        format!("POST {base}/api/pull HTTP/1.1\r\nhost: 127.0.0.1:{port}\r\n\r\n").as_bytes(),
    )
    .await
    .expect("write admin");
    let resp = read_response_head(&mut sock).await;
    assert!(resp.starts_with("HTTP/1.1 403"), "{resp}");
    assert!(resp.contains("not an inference route"), "{resp}");

    // CONNECT (TLS) to the inference route: refused (path gate impossible).
    let mut sock = TcpStream::connect(proxy.addr).await.expect("proxy");
    sock.write_all(format!("CONNECT 127.0.0.1:{port} HTTP/1.1\r\n\r\n").as_bytes())
        .await
        .expect("write connect to route");
    let resp = read_response_head(&mut sock).await;
    assert!(resp.starts_with("HTTP/1.1 403"), "{resp}");
    assert!(resp.contains("plain-HTTP only"), "{resp}");

    // The origin only ever saw the inference request (2 counted: the
    // tunneled none — this proxy instance had no CONNECT success).
    assert_eq!(
        hits.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "denied requests must never reach the origin"
    );
    proxy.stop().await;
}

#[tokio::test]
async fn allowlist_mode_blocks_unlisted_domains() {
    let (_port, _hits) = spawn_origin().await;
    let policy = SessionNetPolicy::allowlist(&["example.org"]);
    let proxy = spawn_egress_proxy(policy, Vec::new()).await.expect("proxy");
    let mut sock = TcpStream::connect(proxy.addr).await.expect("proxy");
    sock.write_all(
        b"GET http://not-allowed.example.net/x HTTP/1.1\r\nhost: not-allowed.example.net\r\n\r\n",
    )
    .await
    .expect("write");
    let resp = read_response_head(&mut sock).await;
    assert!(resp.starts_with("HTTP/1.1 403"), "{resp}");
    assert!(resp.contains("not in the session allowlist"), "{resp}");
    proxy.stop().await;
}

#[tokio::test]
async fn default_inference_routes_cover_the_three_local_servers() {
    let routes = default_inference_routes(
        "http://127.0.0.1:1234",
        "http://127.0.0.1:11434",
        "http://127.0.0.1:8000",
    );
    assert_eq!(routes.len(), 3);
    assert!(routes[0].path_allowed("/v1/models"));
    assert!(!routes[0].path_allowed("/api/v0/models/load")); // LM Studio admin
    assert!(routes[1].path_allowed("/api/chat"));
    assert!(!routes[1].path_allowed("/api/pull")); // Ollama download
    assert!(!routes[1].path_allowed("/api/delete")); // Ollama delete
}
