//! M4-04c end-to-end (ADR-044 §3): relay CA mint → NSS cert9.db
//! injection → trust store built FROM THE NSS ROWS → REAL TLS
//! handshake through the relay with SNI leaf selection → policy gate
//! → upstream origin. Plus the negatives: cross-CA handshake fails,
//! deny-listed host gets a plain 403, and the Luhn PAN scrubber.

use std::sync::Arc;

use axum::routing::get;
use axum::Router;
use policy_security::egress::HostDenyList;
use policy_security::tls_relay::{init_crypto, luhn_valid, scrub_pan, LocalCa, RelayDecision};
use rustls::pki_types::CertificateDer;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn read_back_cert_ders(db_path: &std::path::Path) -> Vec<Vec<u8>> {
    // Trust store built FROM the NSS database — the end-to-end story:
    // whatever lands in cert9.db is what the client trusts. The
    // object-class filter is the sdb.c convention: 4-byte big-endian
    // CK_ULONG in column a0 (CKO_CERTIFICATE = 1).
    let conn = rusqlite::Connection::open(db_path).expect("open cert9.db");
    let mut stmt = conn
        .prepare("SELECT a11 FROM nssPublic WHERE a0 = ?1")
        .expect("select");
    let class_blob: Vec<u8> = 0x0000_0001u32.to_be_bytes().to_vec();
    let rows = stmt
        .query_map([&class_blob], |r| r.get::<_, Vec<u8>>(0))
        .expect("query")
        .collect::<Result<Vec<_>, _>>()
        .expect("rows");
    rows
}

#[tokio::test]
async fn relay_nss_injection_and_real_tls_handshake_end_to_end() {
    init_crypto();
    // Origin: a real loopback HTTP server.
    let origin = TcpListener::bind("127.0.0.1:0").await.expect("origin bind");
    let origin_port = origin.local_addr().expect("addr").port();
    let app = Router::new().route("/ok", get(|| async { "hello-from-origin" }));
    tokio::spawn(async move {
        let _ = axum::serve(origin, app).await;
    });

    // Relay CA + relay listener.
    let ca = Arc::new(LocalCa::generate("LBAP Local Root CA").expect("ca"));
    let relay = TcpListener::bind("127.0.0.1:0").await.expect("relay bind");
    let relay_port = relay.local_addr().expect("addr").port();
    let upstream = format!("127.0.0.1:{origin_port}");
    let deny = HostDenyList::new(&[], &["denied.example"]);
    let ca_for_task = Arc::clone(&ca);
    tokio::spawn(async move {
        loop {
            let Ok((conn, _)) = relay.accept().await else {
                break;
            };
            let ca = Arc::clone(&ca_for_task);
            let upstream = upstream.clone();
            let deny = deny.clone();
            tokio::spawn(async move {
                let _ = policy_security::tls_relay::serve_once(conn, &ca, &deny, &upstream).await;
            });
        }
    });

    // NSS injection into a profile dir; then build the client trust
    // store FROM the cert9.db rows (full circle).
    let profile = tempfile::tempdir().expect("profile dir");
    let report = browser_runtime::nss::inject_ca_into_nss(
        profile.path(),
        &ca.ca_der,
        "LBAP Local Root CA",
        &browser_runtime::nss::der_name_cn("LBAP Local Root CA"),
        ca.serial_as_u64(),
    )
    .expect("inject");
    assert!(report.cert_der_len > 0);
    assert_eq!(report.nickname, "LBAP Local Root CA");

    let ders = read_back_cert_ders(std::path::Path::new(&report.db_path));
    assert_eq!(ders.len(), 1, "one certificate object row");
    assert_eq!(ders[0], ca.ca_der, "NSS row carries the EXACT relay CA");

    // Trust ONLY what cert9.db says.
    let mut roots = rustls::RootCertStore::empty();
    for der in &ders {
        roots
            .add(CertificateDer::from(der.clone()))
            .expect("root add");
    }
    let client_config = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(client_config));

    // REAL handshake + request + response through the relay, SNI =
    // shop.example (the relay mints the leaf for it on demand).
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", relay_port))
        .await
        .expect("tcp to relay");
    let sni = rustls::pki_types::ServerName::try_from("shop.example".to_string()).expect("sni");
    let mut tls = connector.connect(sni, tcp).await.expect("TLS handshake");
    tls.write_all(b"GET /ok HTTP/1.1\r\nHost: shop.example\r\nConnection: close\r\n\r\n")
        .await
        .expect("write");
    let mut response = Vec::new();
    tls.read_to_end(&mut response).await.expect("read");
    let body = String::from_utf8_lossy(&response);
    assert!(
        body.contains("hello-from-origin"),
        "relayed response: {body}"
    );
    assert!(body.starts_with("HTTP/1.1 200"), "{body}");
}

#[tokio::test]
async fn client_trusting_a_different_ca_fails_the_handshake() {
    init_crypto();
    let ca = Arc::new(LocalCa::generate("Some Other CA").expect("ca"));
    let relay = TcpListener::bind("127.0.0.1:0").await.expect("relay bind");
    let relay_port = relay.local_addr().expect("addr").port();
    let ca_for_task = Arc::clone(&ca);
    tokio::spawn(async move {
        loop {
            let Ok((conn, _)) = relay.accept().await else {
                break;
            };
            let ca = Arc::clone(&ca_for_task);
            tokio::spawn(async move {
                let _ = policy_security::tls_relay::serve_once(
                    conn,
                    &ca,
                    &HostDenyList::telemetry_default(),
                    "127.0.0.1:1",
                )
                .await;
            });
        }
    });

    // A client that trusts a DIFFERENT local CA — the relay's leaf is
    // NOT signed by it → the handshake must FAIL (no silent trust).
    let other = LocalCa::generate("Unrelated CA").expect("other ca");
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from(other.ca_der.clone()))
        .expect("root add");
    let config = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", relay_port))
        .await
        .expect("tcp");
    let sni = rustls::pki_types::ServerName::try_from("shop.example".to_string()).expect("sni");
    let result = connector.connect(sni, tcp).await;
    assert!(result.is_err(), "cross-CA handshake must fail: {result:?}");
}

#[tokio::test]
async fn deny_listed_host_gets_a_plain_403_through_tls() {
    init_crypto();
    let ca = Arc::new(LocalCa::generate("LBAP Local Root CA").expect("ca"));
    let relay = TcpListener::bind("127.0.0.1:0").await.expect("relay bind");
    let relay_port = relay.local_addr().expect("addr").port();
    let deny = HostDenyList::new(&[], &["blocked.example"]);
    let ca_for_task = Arc::clone(&ca);
    let deny_for_task = deny.clone();
    tokio::spawn(async move {
        loop {
            let Ok((conn, _)) = relay.accept().await else {
                break;
            };
            let ca = Arc::clone(&ca_for_task);
            let deny = deny_for_task.clone();
            tokio::spawn(async move {
                let decision = policy_security::tls_relay::serve_once(
                    conn,
                    &ca,
                    &deny,
                    "127.0.0.1:1", // never reached for blocked hosts
                )
                .await
                .expect("relay");
                assert!(matches!(
                    decision,
                    RelayDecision::Blocked { ref host, .. } if host == "blocked.example"
                ));
            });
        }
    });

    // Trust store from the NSS-injected CA (same circle as above).
    let profile = tempfile::tempdir().expect("profile");
    let report = browser_runtime::nss::inject_ca_into_nss(
        profile.path(),
        &ca.ca_der,
        "LBAP Local Root CA",
        &browser_runtime::nss::der_name_cn("LBAP Local Root CA"),
        ca.serial_as_u64(),
    )
    .expect("inject");
    let ders = read_back_cert_ders(std::path::Path::new(&report.db_path));
    let mut roots = rustls::RootCertStore::empty();
    for der in &ders {
        roots.add(CertificateDer::from(der.clone())).expect("root");
    }
    let connector = tokio_rustls::TlsConnector::from(Arc::new(
        rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    ));
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", relay_port))
        .await
        .expect("tcp");
    let sni = rustls::pki_types::ServerName::try_from("blocked.example".to_string()).expect("sni");
    let mut tls = connector.connect(sni, tcp).await.expect("handshake");
    tls.write_all(b"GET / HTTP/1.1\r\nHost: blocked.example\r\nConnection: close\r\n\r\n")
        .await
        .expect("write");
    let mut response = Vec::new();
    tls.read_to_end(&mut response).await.expect("read");
    let body = String::from_utf8_lossy(&response);
    assert!(body.starts_with("HTTP/1.1 403"), "blocked: {body}");
    assert!(body.contains("deny list"), "{body}");
}

#[test]
fn luhn_scrubber_protects_the_memory_path() {
    // 4532 0151 1283 0366 is the canonical Luhn-valid test PAN.
    assert!(luhn_valid("4532015112830366"));
    assert!(!luhn_valid("4532015112830367"), "checksum must matter");
    assert!(!luhn_valid("12345"), "short runs untouched");
    let scrubbed = scrub_pan("card 4532015112830366 was used");
    assert_eq!(scrubbed, "card [REDACTED] was used");
    let kept = scrub_pan("order 12345 shipped");
    assert!(kept.contains("12345"), "non-PAN digits survive: {kept}");
}
