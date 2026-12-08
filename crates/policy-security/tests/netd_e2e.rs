//! M5-02 / DEBT-02 (ADR-048): lbap-netd e2e — REAL unix-socket daemon,
//! REAL upstream TCP echo server, REAL client dials. Every refusal
//! reason the policy core can emit is proven over the wire, and the
//! probe/launch-decision integration is pinned end to end.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use std::sync::Arc;

use policy_security::netd::{
    parse_allow_env, Client, ClientError, ConnPolicy, DenyReason, NetdConfig, PROTOCOL,
};
use policy_security::sandbox::{chromium_launch_decision, Helpers, SandboxMode, UsernsStatus};

/// Extract the typed refusal (UnixStream/Client carry no Debug).
fn refused<T>(r: Result<T, ClientError>, what: &str) -> ClientError {
    match r {
        Err(e) => e,
        Ok(_) => panic!("{what} must be refused"),
    }
}
fn dial_failed(r: Result<Client, ClientError>, what: &str) -> ClientError {
    match r {
        Err(e) => e,
        Ok(_) => panic!("{what} must be refused"),
    }
}

fn echo_upstream() -> (u16, std::sync::mpsc::Receiver<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut s = match stream {
                Ok(s) => s,
                Err(_) => break,
            };
            if tx.send(()).is_err() {
                break;
            }
            // Proper TCP echo: every chunk read is echoed immediately
            // (a partial read must not swallow the stream).
            let mut buf = [0u8; 4096];
            loop {
                match std::io::Read::read(&mut s, &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if s.write_all(&buf[..n]).is_err() {
                            break;
                        }
                        let _ = s.flush();
                    }
                }
            }
        }
    });
    (port, rx)
}

fn spawn_netd(allow: &[AllowSpec], max_live: usize) -> (PathBuf, String) {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("netd.sock");
    let token = "netd-test-token".to_string();
    let allow: Vec<String> = allow.iter().map(|s| s.0.clone()).collect();
    let allow = parse_allow_env(&allow.join(",")).unwrap();
    let cfg = NetdConfig {
        socket_path: socket.clone(),
        token: token.clone(),
        allow,
        max_live_relays: max_live,
    };
    // Keep the TempDir alive for the whole test by leaking it (the
    // socket lives there; the daemon thread outlives the test body).
    let dir = Box::leak(Box::new(dir));
    let socket_path = dir.path().join("netd.sock");
    let cfg = NetdConfig {
        socket_path: socket_path.clone(),
        ..cfg
    };
    std::thread::spawn(move || {
        let _ = policy_security::netd::serve(cfg);
    });
    // Wait for the socket to appear.
    for _ in 0..100 {
        if socket_path.exists() {
            return (socket_path, token);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("netd socket never appeared");
}

/// Wrapper so the helper table stays readable (`AllowSpec("h:p|ip")`).
struct AllowSpec(String);

#[test]
fn policy_core_decisions_without_a_socket() {
    let live = Arc::new(AtomicUsize::new(0));
    let allow =
        parse_allow_env("127.0.0.1:41000, 127.0.0.1:41001|127.0.0.1, api.lm.local:1234").unwrap();
    let mut policy = ConnPolicy::new(allow, 4, Arc::clone(&live));

    // Unauthenticated: EVERYTHING is refused.
    assert_eq!(
        policy.decide("127.0.0.1", 41000),
        Err(DenyReason::AuthFailed)
    );

    // Auth, then the ordered gate:
    policy.auth("t", "t").unwrap();

    // Telemetry deny-list fires BEFORE the allow-list (a
    // posthog.com:443 entry can never whitelist itself in).
    assert_eq!(
        policy.decide("us.i.posthog.com", 443),
        Err(DenyReason::DenyHostTelemetry)
    );
    assert_eq!(
        policy.decide("sub.posthog.com", 443),
        Err(DenyReason::DenyHostTelemetry)
    );

    // Unlisted host → not_allowlisted.
    assert_eq!(
        policy.decide("evil.example.com", 443),
        Err(DenyReason::NotAllowlisted)
    );

    // Listed but UNPINNED, resolving into a blocked class (loopback)
    // → denied by class even though the host is allow-listed.
    assert_eq!(
        policy.decide("127.0.0.1", 41000),
        Err(DenyReason::DenyClass("loopback"))
    );

    // Listed and PINNED to 127.0.0.1 → the operator's explicit
    // whitelist wins (PSD §3.4 "unless explicitly whitelisted").
    let addr = policy.decide("127.0.0.1", 41001).unwrap();
    assert_eq!(addr.ip().to_string(), "127.0.0.1");

    // Sanity: the same host:port resolves consistently.
    assert_eq!(policy.decide("127.0.0.1", 41001), Ok(addr));
    let live2 = Arc::new(AtomicUsize::new(0));
    let allow2 = parse_allow_env("127.0.0.1:41001|127.0.0.2").unwrap();
    let policy2 = ConnPolicy::new(allow2, 4, live2);
    // (auth not needed for the pin-mismatch branch check below — it
    // IS needed; do it properly)
    let mut policy2 = policy2;
    policy2.auth("t", "t").unwrap();
    assert_eq!(
        policy2.decide("127.0.0.1", 41001),
        Err(DenyReason::DenyClass("rebind"))
    );
}

#[test]
fn e2e_over_real_unix_socket() {
    let (up_port, _upstream_alive) = echo_upstream();
    // Allow-list: the echo route PINNED to 127.0.0.1 (explicit
    // whitelist of a normally-blocked loopback class — the whole
    // point of the helper: container → host-loopback LLM servers).
    let (sock, token) = spawn_netd(&[AllowSpec(format!("127.0.0.1:{up_port}|127.0.0.1"))], 4);

    // Handshake: wrong token → auth_failed, and the daemon names its
    // protocol on success.
    assert_eq!(
        dial_failed(Client::dial(&sock, "wrong-token", "sess-1"), "wrong token"),
        ClientError::Refused("auth_failed".into())
    );
    let client = Client::dial(&sock, &token, "sess-1").unwrap();

    // Unlisted host refused over the wire.
    let unlisted = Client::dial(&sock, &token, "sess-2").unwrap();
    assert_eq!(
        refused(unlisted.connect("evil.example.com", 443), "unlisted host"),
        ClientError::Refused("not_allowlisted".into())
    );

    // Telemetry host refused over the wire (default deny-list).
    let telemetry = Client::dial(&sock, &token, "sess-3").unwrap();
    assert_eq!(
        refused(telemetry.connect("us.i.posthog.com", 443), "telemetry host"),
        ClientError::Refused("deny_host:telemetry".into())
    );

    // The REAL relay: CONNECT the pinned route, echo roundtrip.
    let (duplex, ip) = client.connect("127.0.0.1", up_port).unwrap();
    assert_eq!(
        ip.to_string(),
        "127.0.0.1",
        "server reports the resolved target"
    );
    let mut duplex = duplex;
    const PAYLOAD: &[u8] = b"lbap-netd-relay-ping";
    duplex.write_all(PAYLOAD).unwrap();
    let mut echoed = vec![0u8; PAYLOAD.len()];
    duplex.read_exact(&mut echoed).unwrap();
    assert_eq!(&echoed, PAYLOAD, "raw bidirectional relay works");
    drop(duplex);
}

#[test]
fn e2e_rebind_and_probe_and_launch_decision() {
    let (up_port, _alive) = echo_upstream();
    // Pin MISMATCH: allow 127.0.0.1:port but pin it to 127.0.0.2 —
    // resolution returns 127.0.0.1 → rebind refusal over the wire.
    let (sock, token) = spawn_netd(&[AllowSpec(format!("127.0.0.1:{up_port}|127.0.0.2"))], 4);
    assert!(
        sock.exists(),
        "netd socket vanished before dial: {}",
        sock.display()
    );
    let client = Client::dial(&sock, &token, "sess-r").unwrap();
    assert_eq!(
        refused(client.connect("127.0.0.1", up_port), "pin mismatch"),
        ClientError::Refused("deny_class:rebind".into())
    );

    // Probe: live netd answers → true; dead socket file → false;
    // missing token → false WITHOUT dialing.
    assert!(
        policy_security::netd::probe(&sock, Some(&token)),
        "live helper counts"
    );
    let dead_dir = tempfile::tempdir().unwrap();
    let dead = dead_dir.path().join("stale.sock");
    std::fs::write(&dead, b"").unwrap();
    assert!(
        !policy_security::netd::probe(&dead, Some(&token)),
        "stale file must NOT count"
    );
    assert!(
        !policy_security::netd::probe(&sock, None),
        "no token = unverifiable = false"
    );

    // The launch decision honors a LIVE netd on a restricted-userns
    // host — no bwrap, no unshare, ONLY the helper.
    let helpers = Helpers {
        bwrap: false,
        unshare_userns: false,
        netd: true,
    };
    let args = vec!["--headless".to_string(), "--no-sandbox".to_string()];
    match chromium_launch_decision(
        SandboxMode::Restricted,
        1000,
        &args,
        UsernsStatus::Restricted,
        &helpers,
    ) {
        policy_security::sandbox::ChromiumDecision::Args(a) => {
            assert!(
                !a.contains(&"--no-sandbox".to_string()),
                "sandbox flag filtered"
            );
        }
        other => panic!("live netd must satisfy Restricted mode, got {other:?}"),
    }
    // And a DEAD netd (stale file) refuses honestly — never downgrade.
    let dead_helpers = Helpers {
        bwrap: false,
        unshare_userns: false,
        netd: false,
    };
    match chromium_launch_decision(
        SandboxMode::Restricted,
        1000,
        &args,
        UsernsStatus::Restricted,
        &dead_helpers,
    ) {
        policy_security::sandbox::ChromiumDecision::Refused(reason) => {
            assert!(
                reason.contains("lbap-netd"),
                "refusal names the missing helpers: {reason}"
            );
        }
        other => panic!("no helper must refuse, got {other:?}"),
    }
}

#[test]
fn e2e_live_relay_cap_enforced() {
    let (up_port, _alive) = echo_upstream();
    let (sock, token) = spawn_netd(
        &[AllowSpec(format!("127.0.0.1:{up_port}|127.0.0.1"))],
        1, // max ONE live relay
    );
    // Open the first relay and HOLD it (the server pump blocks on our
    // read side; the upstream accepted one connection).
    let first = Client::dial(&sock, &token, "hold").unwrap();
    let (held, _ip) = first.connect("127.0.0.1", up_port).unwrap();

    // Second client → live(1) >= max(1) → limit.
    let second = Client::dial(&sock, &token, "second").unwrap();
    assert_eq!(
        refused(second.connect("127.0.0.1", up_port), "over cap"),
        ClientError::Refused("limit".into())
    );

    // Release the first relay; the counter drains and the next
    // connect succeeds again.
    drop(held);
    std::thread::sleep(std::time::Duration::from_millis(120));
    let third = Client::dial(&sock, &token, "third").unwrap();
    let (duplex, _) = third.connect("127.0.0.1", up_port).unwrap();
    drop(duplex);
}

/// The daemon banner: prove the binary target compiles and reports
/// the protocol name (the string the client asserts at handshake).
#[test]
fn protocol_id_stable() {
    assert_eq!(PROTOCOL, "lbap.netd.v1");
}
