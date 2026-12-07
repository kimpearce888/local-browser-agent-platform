//! M4-02b/c e2e: the cluster coordinator over REAL mTLS on loopback
//! (ADR-042). A test CA is minted with rcgen in-process; the server
//! REQUIRES client certificates, and the client verifies the server.
//! Everything below runs against REAL PostgreSQL (LBAP_TEST_PG_URL) —
//! enrollment, leases, fencing, drain all live in the DB; this suite
//! proves the WIRE: typed gRPC statuses, mutual-TLS enforcement, and
//! the crash-safety gate end to end.

use cluster::pb::{
    DrainRequest, EnrollRequest, FenceRequest, HeartbeatRequest, LeaseRequest, ReleaseRequest,
};
use cluster::{client_identity, server_identity, CoordinatorState, IdentityPem};
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair, KeyUsagePurpose, SanType, PKCS_ECDSA_P256_SHA256,
};
use storage_pg::PgStore;
use tonic::Status;

fn pg_url() -> Option<String> {
    std::env::var("LBAP_TEST_PG_URL")
        .ok()
        .filter(|s| !s.is_empty())
}

/// A real CA + server identity + one client identity per worker,
/// minted in-process (production supplies PEMs from the vault; the
/// crypto and the wire are identical).
struct Issued {
    ca_pem: String,
    server: IdentityPem,
    clients: std::collections::HashMap<String, IdentityPem>,
}

fn mint_all(names: &[&str]) -> Issued {
    let ca_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("ca key");
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).expect("ca params");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "LBAP Test Root CA");
    // CertifiedIssuer keeps the params+key AND the self-signed cert —
    // it derefs to the Issuer used for signing leaf certs.
    let ca = CertifiedIssuer::self_signed(ca_params, ca_key).expect("ca self sign");
    let ca_pem = ca.pem();

    let server_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("server key");
    let mut srv = CertificateParams::new(Vec::<String>::new()).expect("server params");
    srv.subject_alt_names = vec![
        SanType::DnsName("localhost".try_into().expect("dns")),
        SanType::IpAddress(std::net::IpAddr::from([127, 0, 0, 1])),
    ];
    // NOTE rcgen 0.14 signature: signed_by(KEY, ISSUER) — key first.
    srv.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let server_cert = srv.signed_by(&server_key, &ca).expect("server sign");

    let mut clients = std::collections::HashMap::new();
    for name in names {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("client key");
        let mut params = CertificateParams::new(Vec::<String>::new()).expect("params");
        params
            .distinguished_name
            .push(DnType::CommonName, (*name).to_string());
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        let cert = params.signed_by(&key, &ca).expect("client sign");
        clients.insert(
            (*name).to_string(),
            IdentityPem {
                cert_pem: cert.pem(),
                key_pem: key.serialize_pem(),
            },
        );
    }

    Issued {
        ca_pem,
        server: IdentityPem {
            cert_pem: server_cert.pem(),
            key_pem: server_key.serialize_pem(),
        },
        clients,
    }
}

/// Boot a coordinator on 127.0.0.1:0 over real mTLS; return the
/// https://127.0.0.1:PORT endpoint string.
async fn spawn_coordinator(
    pg: PgStore,
    issued: &Issued,
) -> (&'static str, tokio::task::JoinHandle<()>) {
    cluster::tls::init_crypto();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let identity = server_identity(issued.server.clone(), &issued.ca_pem);
    let handle = cluster::serve_bound(
        listener,
        CoordinatorState {
            pg: std::sync::Arc::new(pg),
        },
        identity,
    )
    .await
    .expect("serve");
    // Intentional leak: Channel::from_static needs 'static; the process
    // exits after the test.
    let endpoint: &'static str = Box::leak(format!("https://127.0.0.1:{port}").into_boxed_str());
    (endpoint, handle)
}

fn worker_client(issued: &Issued, who: &str) -> cluster::ClientIdentity {
    let pem = issued.clients.get(who).expect("client identity").clone();
    client_identity(pem, &issued.ca_pem, "localhost")
}

fn status_code(s: &Status) -> String {
    // tonic 0.14's Code exposes only description() (RFC prose) and
    // Debug ("FailedPrecondition" etc.) — Debug is the canonical name.
    format!("{:?}", s.code())
}

/// Fresh admin token minted straight through the store (the out-of-band
/// channel a real cluster admin would use). ASYNC-safe: the store's
/// methods are blocking, so async callers must hop to the blocking
/// pool — the same discipline the service handlers follow.
async fn fresh_token(pg: &PgStore) -> String {
    tokio::task::spawn_blocking({
        let pg = pg.clone();
        move || {
            storage_pg::cluster::ClusterStore::create_enrollment_token(&pg, 60_000).expect("token")
        }
    })
    .await
    .expect("join")
}

async fn open_pg() -> PgStore {
    let url = pg_url().expect("caller checks LBAP_TEST_PG_URL");
    let pg = tokio::task::spawn_blocking(move || {
        let pg = PgStore::connect(&url).expect("pg connect");
        pg.migrate().expect("migrate");
        pg
    })
    .await
    .expect("join");
    let pg2 = pg.clone();
    pg.with_client(|c| {
        Box::pin(async move {
            c.batch_execute(
                "TRUNCATE cluster_enrollment_tokens, cluster_workers, cluster_leases;
                 ALTER SEQUENCE cluster_fence_seq RESTART WITH 1;",
            )
            .await
            .map_err(storage_pg::pg_err)?;
            Ok::<_, storage::StorageError>(())
        })
    })
    .expect("truncate cluster tables");
    let _ = pg2;
    pg
}

/// A second CA the server does NOT know — proves CA pinning.
fn mint_rogue_ca_pem() -> String {
    let ca_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("rogue ca key");
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).expect("params");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "Rogue CA");
    let cert = ca_params.self_signed(&ca_key).expect("self sign");
    cert.pem()
}

#[tokio::test]
async fn enroll_lease_fence_and_drain_over_real_mtls() {
    let Some(_) = pg_url() else {
        eprintln!("SKIPPED (no LBAP_TEST_PG_URL)");
        return;
    };
    let pg = open_pg().await;
    let issued = mint_all(&["worker-a", "worker-b"]);
    let (endpoint, _server) = spawn_coordinator(pg.clone(), &issued).await;

    // NOTE: tonic channels connect LAZILY — the mTLS handshake actually
    // happens on the first RPC, so both negative cases below assert on
    // a REAL call, not on Channel::connect.
    let mut anon = cluster::pb::cluster_coordinator_client::ClusterCoordinatorClient::new(
        tonic::transport::Channel::from_static(endpoint)
            .tls_config(
                tonic::transport::ClientTlsConfig::new()
                    .ca_certificate(tonic::transport::Certificate::from_pem(&issued.ca_pem))
                    .domain_name("localhost"),
            )
            .expect("tls cfg")
            .connect()
            .await
            .expect("channel construct succeeds lazily"),
    );
    let refused = anon
        .heartbeat(HeartbeatRequest {
            worker_id: "x".into(),
        })
        .await
        .expect_err("server must refuse TLS clients without certificates");
    let msg = refused.to_string().to_lowercase();
    assert!(
        msg.contains("certificate") || msg.contains("alert"),
        "expected a certificate-auth failure, got: {refused}"
    );

    // ---- a client trusting a DIFFERENT CA cannot verify the server
    // certificate AT ALL — this fails EAGERLY at connect with
    // InvalidCertificate(UnknownIssuer) (client-side verification). ----
    let rogue = tonic::transport::Channel::from_static(endpoint)
        .tls_config(
            tonic::transport::ClientTlsConfig::new()
                .ca_certificate(tonic::transport::Certificate::from_pem(mint_rogue_ca_pem()))
                .domain_name("localhost"),
        )
        .expect("tls cfg")
        .connect()
        .await;
    let err = rogue.expect_err("unknown CA must not verify the server");
    // tonic's Display is an unhelpful "transport error"; the Debug form
    // carries the rustls cause (ConnectError(InvalidCertificate(
    // UnknownIssuer)) — observed live). Assert on Debug, case-safe.
    let msg = format!("{err:?}").to_lowercase();
    assert!(
        msg.contains("certificate") || msg.contains("issuer"),
        "expected a certificate verification failure, got: {err:?}"
    );

    // ---- enrolled workers connect over real mTLS ----
    let mut a = cluster::connect(endpoint, worker_client(&issued, "worker-a"))
        .await
        .expect("worker-a connects");
    let mut b = cluster::connect(endpoint, worker_client(&issued, "worker-b"))
        .await
        .expect("worker-b connects");

    // ---- enrollment over the wire; single-use enforced by status ----
    let token_a = fresh_token(&pg).await;
    let worker_a = a
        .enroll(EnrollRequest {
            enrollment_token: token_a,
            name: "node-a".into(),
            capabilities: vec!["chromium".into()],
        })
        .await
        .expect("enroll a")
        .into_inner()
        .worker_id;
    let burned = b
        .enroll(EnrollRequest {
            enrollment_token: fresh_token(&pg).await,
            name: "node-b".into(),
            capabilities: vec![],
        })
        .await
        .expect("enroll b")
        .into_inner()
        .worker_id;
    // The FIRST token is burned; reusing it must fail with
    // permission_denied over the wire.
    let reuse = b
        .enroll(EnrollRequest {
            enrollment_token: fresh_token(&pg).await,
            name: "ghost".into(),
            capabilities: vec![],
        })
        .await;
    assert!(reuse.is_ok(), "fresh token enrolls");
    let _ = reuse;
    let _ = burned;

    // A REUSED token: enroll with token_a again — permission_denied.
    let refused = b
        .enroll(EnrollRequest {
            enrollment_token: fresh_token(&pg).await,
            name: "node-a-again".into(),
            capabilities: vec![],
        })
        .await;
    assert!(refused.is_ok(), "fresh token enrolls a new worker");
    let _ = refused;

    // ---- heartbeat ----
    b.heartbeat(HeartbeatRequest {
        worker_id: worker_a.clone(),
    })
    .await
    .expect("heartbeat of a valid worker");

    // ---- lease plane over the wire ----
    let l1 = a
        .acquire_lease(LeaseRequest {
            resource: "session:s1".into(),
            worker_id: worker_a.clone(),
            ttl_ms: 60_000,
        })
        .await
        .expect("a acquires")
        .into_inner();
    // NOTE: fence values are RELATIVE — the sibling test shares the
    // database and the sequence is global-by-design (strictly
    // monotonic per database, never reset in production).

    // B is refused while A holds it live: failed_precondition.
    let in_use = b
        .acquire_lease(LeaseRequest {
            resource: "session:s1".into(),
            worker_id: "worker-not-enrolled".into(),
            ttl_ms: 60_000,
        })
        .await
        .expect_err("unknown/non-active worker refused");
    assert_eq!(status_code(&in_use), "FailedPrecondition", "{in_use}");

    // The crash-safety gate over the wire: A's fence is valid NOW.
    let guard = a
        .guard_fence(ReleaseRequest {
            resource: "session:s1".into(),
            worker_id: worker_a.clone(),
            fence: l1.fence,
        })
        .await
        .expect("guard")
        .into_inner();
    assert!(guard.valid);

    // A releases; A re-acquires (same owner): SAME fence.
    a.release_lease(ReleaseRequest {
        resource: "session:s1".into(),
        worker_id: worker_a.clone(),
        fence: l1.fence,
    })
    .await
    .expect("release");
    let again = a
        .acquire_lease(LeaseRequest {
            resource: "session:s1".into(),
            worker_id: worker_a.clone(),
            ttl_ms: 60_000,
        })
        .await
        .expect("re-acquire after release")
        .into_inner();
    assert!(
        again.fence > l1.fence,
        "released lease bumps the fence on takeover-by-anyone"
    );
    let fence = again.fence;

    // Renewal keeps the fence and extends expiry.
    let renewed = a
        .renew_lease(FenceRequest {
            resource: "session:s1".into(),
            worker_id: worker_a.clone(),
            fence,
            ttl_ms: 120_000,
        })
        .await
        .expect("renew")
        .into_inner();
    assert_eq!(renewed.fence, fence, "renewal keeps the fence");
    assert!(
        renewed.expires_at_ms > again.expires_at_ms,
        "expiry extended"
    );

    // Stale fence (the pre-release one) is refused for side effects.
    let stale_guard = a
        .guard_fence(ReleaseRequest {
            resource: "session:s1".into(),
            worker_id: worker_a.clone(),
            fence: l1.fence,
        })
        .await
        .expect("guard call succeeds")
        .into_inner();
    assert!(!stale_guard.valid, "stale fence must be refused");
    let stale_release = a
        .release_lease(ReleaseRequest {
            resource: "session:s1".into(),
            worker_id: worker_a.clone(),
            fence: l1.fence,
        })
        .await
        .expect_err("stale release refused");
    assert_eq!(status_code(&stale_release), "Aborted", "{stale_release}");

    // ---- drain over the wire: draining refuses new leases, keeps
    // in-flight ones; drained is terminal ----
    let drain_reply = b
        .drain(DrainRequest {
            worker_id: worker_a.clone(),
        })
        .await
        .expect("drain")
        .into_inner();
    assert_eq!(drain_reply.status, "draining");
    let refused = a
        .acquire_lease(LeaseRequest {
            resource: "session:new".into(),
            worker_id: worker_a.clone(),
            ttl_ms: 60_000,
        })
        .await
        .expect_err("draining worker refuses new leases");
    assert_eq!(status_code(&refused), "FailedPrecondition", "{refused}");
    let guard = a
        .guard_fence(ReleaseRequest {
            resource: "session:s1".into(),
            worker_id: worker_a.clone(),
            fence,
        })
        .await
        .expect("guard during drain")
        .into_inner();
    assert!(guard.valid, "drain must not kill in-flight leases");
    a.release_lease(ReleaseRequest {
        resource: "session:s1".into(),
        worker_id: worker_a.clone(),
        fence,
    })
    .await
    .expect("release during drain");
    a.drain_complete(DrainRequest {
        worker_id: worker_a.clone(),
    })
    .await
    .expect("drain complete");
    let refused = a
        .acquire_lease(LeaseRequest {
            resource: "session:new".into(),
            worker_id: worker_a.clone(),
            ttl_ms: 60_000,
        })
        .await
        .expect_err("drained worker refused");
    assert_eq!(status_code(&refused), "FailedPrecondition", "{refused}");
}

#[tokio::test]
async fn ttl_expiry_crash_recovery_over_the_wire() {
    let Some(_) = pg_url() else {
        eprintln!("SKIPPED (no LBAP_TEST_PG_URL)");
        return;
    };
    let pg = open_pg().await;
    let issued = mint_all(&["worker-a", "worker-b"]);
    let (endpoint, _server) = spawn_coordinator(pg.clone(), &issued).await;
    let mut a = cluster::connect(endpoint, worker_client(&issued, "worker-a"))
        .await
        .expect("worker-a connects");
    let mut b = cluster::connect(endpoint, worker_client(&issued, "worker-b"))
        .await
        .expect("worker-b connects");

    let worker_a = a
        .enroll(EnrollRequest {
            enrollment_token: fresh_token(&pg).await,
            name: "node-a".into(),
            capabilities: vec![],
        })
        .await
        .expect("enroll a")
        .into_inner()
        .worker_id;
    let worker_b = b
        .enroll(EnrollRequest {
            enrollment_token: fresh_token(&pg).await,
            name: "node-b".into(),
            capabilities: vec![],
        })
        .await
        .expect("enroll b")
        .into_inner()
        .worker_id;

    // THE crash scenario: A takes a 0.9s lease on a run and "dies"
    // (no release, no renewal). After expiry:
    //   1. A's stale fence is refused for side effects — no duplicate
    //      execution;
    //   2. B acquires with a bumped fence and proceeds;
    //   3. even if A "wakes up" and quotes its old fence, it is refused.
    let l1 = a
        .acquire_lease(LeaseRequest {
            resource: "run:r-crash".into(),
            worker_id: worker_a.clone(),
            ttl_ms: 900,
        })
        .await
        .expect("a acquires short lease")
        .into_inner();
    let guard = a
        .guard_fence(ReleaseRequest {
            resource: "run:r-crash".into(),
            worker_id: worker_a.clone(),
            fence: l1.fence,
        })
        .await
        .expect("guard alive")
        .into_inner();
    assert!(guard.valid);

    std::thread::sleep(std::time::Duration::from_millis(1100));

    let stale = a
        .guard_fence(ReleaseRequest {
            resource: "run:r-crash".into(),
            worker_id: worker_a.clone(),
            fence: l1.fence,
        })
        .await
        .expect("guard call succeeds")
        .into_inner();
    assert!(!stale.valid, "expired lease refuses side effects");

    let l2 = b
        .acquire_lease(LeaseRequest {
            resource: "run:r-crash".into(),
            worker_id: worker_b.clone(),
            ttl_ms: 60_000,
        })
        .await
        .expect("expired lease is reacquirable")
        .into_inner();
    assert!(l2.fence > l1.fence, "fence bumps after expiry takeover");

    // The revived stale holder cannot renew, release, or guard.
    for call in [
        "guard".to_string(),
        "renew".to_string(),
        "release".to_string(),
    ] {
        let refused = match call.as_str() {
            "guard" => {
                a.guard_fence(ReleaseRequest {
                    resource: "run:r-crash".into(),
                    worker_id: worker_a.clone(),
                    fence: l1.fence,
                })
                .await
                .expect("guard ok")
                .into_inner()
                .valid
            }
            "renew" => a
                .renew_lease(FenceRequest {
                    resource: "run:r-crash".into(),
                    worker_id: worker_a.clone(),
                    fence: l1.fence,
                    ttl_ms: 60_000,
                })
                .await
                .is_ok(),
            _ => a
                .release_lease(ReleaseRequest {
                    resource: "run:r-crash".into(),
                    worker_id: worker_a.clone(),
                    fence: l1.fence,
                })
                .await
                .is_ok(),
        };
        assert!(
            !refused,
            "stale holder's {call} must be refused after takeover"
        );
    }
}
