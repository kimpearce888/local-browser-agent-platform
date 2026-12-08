//! M5-03 / DEBT-03 e2e (ADR-049): run-dispatch supervisor wiring over
//! REAL mTLS on loopback + REAL PostgreSQL. The ADR-042 harness is
//! reused verbatim (rcgen CA, per-worker client identities,
//! `serve_bound` on 127.0.0.1:0); the dispatch plane rides the SAME
//! service. Proves: assignment push with a live fence, fence-quoted
//! reporting (running → terminal), stale/wrong-fence rejection,
//! duplicate-dispatch impossibility across two workers, drain
//! starvation, and expired-claim requeue with old-fence rejection.

use std::time::Duration;

use cluster::pb::{
    cluster_coordinator_client::ClusterCoordinatorClient, DrainRequest, EnrollRequest,
    FenceRequest, ReportRequest, WatchRequest,
};
use cluster::{client_identity, server_identity, CoordinatorState, IdentityPem};
use core_domain::LbapId;
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair, KeyUsagePurpose, SanType, PKCS_ECDSA_P256_SHA256,
};
use storage_pg::cluster::ClusterStore;
use storage_pg::{PgRunStore, PgStore};
use tonic::transport::Channel;
use tonic::Status;

fn pg_url() -> Option<String> {
    std::env::var("LBAP_TEST_PG_URL")
        .ok()
        .filter(|s| !s.is_empty())
}

// ------------------------------------------------------- harness (ADR-042, verbatim shape)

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
    let ca = CertifiedIssuer::self_signed(ca_params, ca_key).expect("ca self sign");

    let server_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("server key");
    let mut srv = CertificateParams::new(Vec::<String>::new()).expect("server params");
    srv.subject_alt_names = vec![
        SanType::DnsName("localhost".try_into().expect("dns")),
        SanType::IpAddress(std::net::IpAddr::from([127, 0, 0, 1])),
    ];
    srv.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    // NOTE rcgen 0.14 signature: signed_by(KEY, ISSUER) — key first.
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
        ca_pem: ca.pem(),
        server: IdentityPem {
            cert_pem: server_cert.pem(),
            key_pem: server_key.serialize_pem(),
        },
        clients,
    }
}

/// Boot a coordinator (claim TTL configurable — the expiry test uses a
/// tiny one) on 127.0.0.1:0 over real mTLS. The DISPATCH LOOP IS
/// EXPLICIT (ADR-049: the server never supervises secretly).
async fn spawn_coordinator(
    pg: PgStore,
    issued: &Issued,
    claim_ttl_ms: i64,
    loop_interval: Duration,
) -> (&'static str, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let endpoint: &'static str = Box::leak(format!("https://localhost:{port}").into_boxed_str());
    let identity = server_identity(issued.server.clone(), &issued.ca_pem);
    let state = CoordinatorState::new(std::sync::Arc::new(pg), claim_ttl_ms);
    cluster::dispatch::spawn_loop(state.hub.clone(), loop_interval);
    let handle = cluster::serve_bound(listener, state, identity)
        .await
        .expect("serve");
    (endpoint, handle)
}

fn worker_client(issued: &Issued, who: &str) -> cluster::ClientIdentity {
    let pem = issued.clients.get(who).expect("client identity").clone();
    client_identity(pem, &issued.ca_pem, "localhost")
}

fn status_code(s: &Status) -> String {
    format!("{:?}", s.code())
}

async fn fresh_token(pg: &PgStore) -> String {
    tokio::task::spawn_blocking({
        let pg = pg.clone();
        move || ClusterStore::create_enrollment_token(&pg, 60_000).expect("token")
    })
    .await
    .expect("join")
}

/// Process-wide migration guard (the storage-pg suites' pattern, in
/// its async-safe form): concurrent `migrate()` calls race CREATE
/// TABLE against pg_type and crash. Hold the guard for the WHOLE test.
async fn test_lock() -> tokio::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await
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
    pg.with_client(|c| {
        Box::pin(async move {
            c.batch_execute(
                "TRUNCATE cluster_enrollment_tokens, cluster_workers, cluster_leases, runs;
                 ALTER SEQUENCE cluster_fence_seq RESTART WITH 1;",
            )
            .await
            .map_err(storage_pg::pg_err)?;
            Ok::<_, storage::StorageError>(())
        })
    })
    .expect("truncate tables");
    pg
}

/// Enroll over the WIRE (mTLS + single-use token minted with the
/// test-owned PG handle — the out-of-band admin channel).
async fn enroll_with(
    pg: &PgStore,
    client: &mut ClusterCoordinatorClient<Channel>,
    name: &str,
) -> String {
    let token = fresh_token(pg).await;
    let reply = client
        .enroll(EnrollRequest {
            enrollment_token: token,
            name: name.to_string(),
            capabilities: vec!["browser".into(), "python".into()],
        })
        .await
        .expect("enroll")
        .into_inner();
    reply.worker_id
}

/// Insert a run and push it through the legal graph to `queued` with a
/// task attached — the dispatch feed.
async fn queue_run(pg: &PgStore, task: &str) -> LbapId {
    tokio::task::spawn_blocking({
        let pg = pg.clone();
        let task = task.to_string();
        move || {
            let created = PgRunStore::create(&pg, LbapId::generate(), LbapId::generate(), None)
                .expect("create");
            let id = created.record.id;
            PgRunStore::set_task(&pg, id, &task).expect("task");
            PgRunStore::transition(&pg, id, core_domain::RunState::Validating).expect("t1");
            PgRunStore::transition(&pg, id, core_domain::RunState::Queued).expect("t2");
            id
        }
    })
    .await
    .expect("join")
}

async fn run_state(pg: &PgStore, run_id: &LbapId) -> String {
    let pg = pg.clone();
    let id = *run_id;
    tokio::task::spawn_blocking(move || {
        PgRunStore::get(&pg, id)
            .expect("get")
            .expect("run exists")
            .run_status
            .to_string()
    })
    .await
    .expect("join")
}

async fn next_assignment(
    stream: &mut tonic::Streaming<cluster::pb::DispatchAssignment>,
    what: &str,
) -> cluster::pb::DispatchAssignment {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let item = tokio::time::timeout_at(deadline, stream.message())
        .await
        .unwrap_or_else(|_| panic!("{what}: no assignment within 5s"))
        .expect("{what}: stream ok")
        .expect("{what}: assignment item");
    item
}

// ------------------------------------------------------------- tests

#[tokio::test]
async fn dispatch_assignment_report_and_fence_gate() {
    let Some(_) = pg_url() else {
        eprintln!("skip: LBAP_TEST_PG_URL not set (CI provides a real PostgreSQL)");
        return;
    };
    let _lock = test_lock().await;
    let pg = open_pg().await;
    let issued = mint_all(&["w1"]);
    let (endpoint, _server) =
        spawn_coordinator(pg.clone(), &issued, 10_000, Duration::from_millis(30)).await;
    let mut client = cluster::connect(endpoint, worker_client(&issued, "w1"))
        .await
        .expect("dial");
    let worker_id = enroll_with(&pg, &mut client, "w1").await;

    // Subscribe: the worker's dispatch mailbox.
    let mut stream = client
        .watch_dispatches(WatchRequest {
            worker_id: worker_id.clone(),
        })
        .await
        .expect("watch")
        .into_inner();

    let run = queue_run(&pg, "collect invoices from the shared drive").await;
    let run_id = run.to_string();

    // The supervisor pushes the claim: run_id + task + a LIVE fence.
    let a = next_assignment(&mut stream, "first dispatch").await;
    assert_eq!(a.run_id, run_id);
    assert_eq!(a.task, "collect invoices from the shared drive");
    assert_eq!(a.resource, format!("run:{run_id}"));
    assert!(a.fence > 0, "the claim carries a fence");
    let fence = a.fence;

    // The fence is live: GuardFence confirms the side-effect gate.
    let guard = client
        .guard_fence(cluster::pb::ReleaseRequest {
            resource: a.resource.clone(),
            worker_id: worker_id.clone(),
            fence,
        })
        .await
        .expect("guard")
        .into_inner();
    assert!(guard.valid, "claimed fence must be live");

    // Fence-quoted reporting: running, then completed.
    client
        .report_dispatch(ReportRequest {
            run_id: run_id.clone(),
            worker_id: worker_id.clone(),
            fence,
            outcome: "running".into(),
        })
        .await
        .expect("report running");
    assert_eq!(run_state(&pg, &run).await, "running");

    client
        .report_dispatch(ReportRequest {
            run_id: run_id.clone(),
            worker_id: worker_id.clone(),
            fence,
            outcome: "completed".into(),
        })
        .await
        .expect("report completed");
    assert_eq!(run_state(&pg, &run).await, "completed");

    // Terminal outcome deletes the lease: no zombie fence-blocker.
    let resource = format!("run:{run_id}");
    let lease = tokio::task::spawn_blocking({
        let pg = pg.clone();
        move || ClusterStore::get_lease(&pg, &resource)
    })
    .await
    .expect("join")
    .expect("get_lease");
    assert!(lease.is_none(), "terminal dispatch must drop the lease");

    // A replay of the SAME report is now stale (lease gone) — the
    // duplicate-side-effect guard, end to end.
    let err = client
        .report_dispatch(ReportRequest {
            run_id: run_id.clone(),
            worker_id: worker_id.clone(),
            fence,
            outcome: "completed".into(),
        })
        .await
        .expect_err("replay must fail");
    assert_eq!(status_code(&err), "Aborted", "stale fence -> aborted");
    assert_eq!(run_state(&pg, &run).await, "completed");
}

#[tokio::test]
async fn wrong_fence_is_aborted_and_run_untouched() {
    let Some(_) = pg_url() else {
        eprintln!("skip: LBAP_TEST_PG_URL not set");
        return;
    };
    let _lock = test_lock().await;
    let pg = open_pg().await;
    let issued = mint_all(&["w1"]);
    let (endpoint, _server) =
        spawn_coordinator(pg.clone(), &issued, 10_000, Duration::from_millis(30)).await;
    let mut client = cluster::connect(endpoint, worker_client(&issued, "w1"))
        .await
        .expect("dial");
    let worker_id = enroll_with(&pg, &mut client, "w1").await;
    let mut stream = client
        .watch_dispatches(WatchRequest {
            worker_id: worker_id.clone(),
        })
        .await
        .expect("watch")
        .into_inner();
    let run = queue_run(&pg, "evil replay probe").await;
    let run_id = run.to_string();
    let a = next_assignment(&mut stream, "dispatch").await;

    // WRONG fence (off by one): aborted, run row untouched.
    let err = client
        .report_dispatch(ReportRequest {
            run_id: run_id.clone(),
            worker_id: worker_id.clone(),
            fence: a.fence + 1,
            outcome: "completed".into(),
        })
        .await
        .expect_err("wrong fence must fail");
    assert_eq!(status_code(&err), "Aborted");
    assert_eq!(run_state(&pg, &run).await, "provisioning");

    // The CORRECT fence still works after a rejected forgery attempt.
    client
        .report_dispatch(ReportRequest {
            run_id: run_id.clone(),
            worker_id: worker_id.clone(),
            fence: a.fence,
            outcome: "running".into(),
        })
        .await
        .expect("correct fence still gates");
    assert_eq!(run_state(&pg, &run).await, "running");
}

#[tokio::test]
async fn two_workers_never_receive_the_same_run() {
    let Some(_) = pg_url() else {
        eprintln!("skip: LBAP_TEST_PG_URL not set");
        return;
    };
    let _lock = test_lock().await;
    let pg = open_pg().await;
    let issued = mint_all(&["wa", "wb"]);
    let (endpoint, _server) =
        spawn_coordinator(pg.clone(), &issued, 10_000, Duration::from_millis(30)).await;
    let mut ca = cluster::connect(endpoint, worker_client(&issued, "wa"))
        .await
        .expect("dial a");
    let mut cb = cluster::connect(endpoint, worker_client(&issued, "wb"))
        .await
        .expect("dial b");
    let wa = enroll_with(&pg, &mut ca, "wa").await;
    let wb = enroll_with(&pg, &mut cb, "wb").await;
    let mut sa = ca
        .watch_dispatches(WatchRequest {
            worker_id: wa.clone(),
        })
        .await
        .expect("watch a")
        .into_inner();
    let mut sb = cb
        .watch_dispatches(WatchRequest {
            worker_id: wb.clone(),
        })
        .await
        .expect("watch b")
        .into_inner();

    let r1 = queue_run(&pg, "task one").await;
    let r2 = queue_run(&pg, "task two").await;
    let (run1, run2) = (r1.to_string(), r2.to_string());

    let got_a = next_assignment(&mut sa, "worker a").await;
    let got_b = next_assignment(&mut sb, "worker b").await;

    // Distinct runs, distinct fences, both claims visible in PG.
    assert_ne!(got_a.run_id, got_b.run_id, "no double dispatch");
    assert_ne!(
        got_a.fence, got_b.fence,
        "fences are per-resource monotonic but distinct claims differ"
    );
    let mut both = vec![got_a.run_id.clone(), got_b.run_id.clone()];
    both.sort();
    let mut want = vec![run1.clone(), run2.clone()];
    want.sort();
    assert_eq!(both, want, "each queued run was dispatched exactly once");

    // Both runs are in provisioning — claimed atomically.
    assert_eq!(run_state(&pg, &r1).await, "provisioning");
    assert_eq!(run_state(&pg, &r2).await, "provisioning");
}

#[tokio::test]
async fn drained_worker_gets_nothing_and_queue_survives() {
    let Some(_) = pg_url() else {
        eprintln!("skip: LBAP_TEST_PG_URL not set");
        return;
    };
    let _lock = test_lock().await;
    let pg = open_pg().await;
    let issued = mint_all(&["w1"]);
    let (endpoint, _server) =
        spawn_coordinator(pg.clone(), &issued, 10_000, Duration::from_millis(30)).await;
    let mut client = cluster::connect(endpoint, worker_client(&issued, "w1"))
        .await
        .expect("dial");
    let worker_id = enroll_with(&pg, &mut client, "w1").await;
    let mut stream = client
        .watch_dispatches(WatchRequest {
            worker_id: worker_id.clone(),
        })
        .await
        .expect("watch")
        .into_inner();

    // Drain BEFORE queueing: the worker stays subscribed but
    // claim_next_run refuses it (the active-worker rule).
    client
        .drain(DrainRequest {
            worker_id: worker_id.clone(),
        })
        .await
        .expect("drain");

    let run = queue_run(&pg, "must starve while draining").await;
    tokio::time::sleep(Duration::from_millis(250)).await;

    // No assignment arrived within a generous window. The queue is
    // intact for a healthy worker.
    let arrived = tokio::time::timeout(Duration::from_millis(300), stream.message()).await;
    assert!(
        arrived.is_err(),
        "a draining worker must not receive dispatches"
    );
    let status = tokio::task::spawn_blocking({
        let pg = pg.clone();
        move || ClusterStore::get_worker(&pg, &worker_id)
    })
    .await
    .expect("join")
    .expect("get_worker")
    .expect("worker exists");
    assert_eq!(status.status, "draining");
    assert_eq!(run_state(&pg, &run).await, "queued", "run stays queued");
}

#[tokio::test]
async fn expired_claim_requeues_and_old_fence_dies() {
    let Some(_) = pg_url() else {
        eprintln!("skip: LBAP_TEST_PG_URL not set");
        return;
    };
    let _lock = test_lock().await;
    let pg = open_pg().await;
    let issued = mint_all(&["w1"]);
    // Tiny claim TTL + fast loop: the requeue path is REAL here.
    let (endpoint, _server) =
        spawn_coordinator(pg.clone(), &issued, 120, Duration::from_millis(40)).await;
    let mut client = cluster::connect(endpoint, worker_client(&issued, "w1"))
        .await
        .expect("dial");
    let worker_id = enroll_with(&pg, &mut client, "w1").await;
    let mut stream = client
        .watch_dispatches(WatchRequest {
            worker_id: worker_id.clone(),
        })
        .await
        .expect("watch")
        .into_inner();

    let run = queue_run(&pg, "crash-recovery probe").await;
    let run_id = run.to_string();

    // First claim (the worker never reports).
    let first = next_assignment(&mut stream, "first claim").await;
    assert_eq!(first.run_id, run_id);
    let old_fence = first.fence;

    // TTL (120 ms) expires; the loop requeues the provisioning run.
    // The run comes BACK: same run, NEW fence.
    let second = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let a = next_assignment(&mut stream, "reclaimed assignment").await;
            if a.run_id == run_id {
                return a;
            }
        }
    })
    .await
    .expect("requeue within 5s");
    assert!(
        second.fence > old_fence,
        "re-minted fence is strictly newer"
    );

    // The OLD worker's late report quotes the OLD fence: rejected.
    let err = client
        .report_dispatch(ReportRequest {
            run_id: run_id.clone(),
            worker_id: worker_id.clone(),
            fence: old_fence,
            outcome: "completed".into(),
        })
        .await
        .expect_err("stale fence after requeue must fail");
    assert_eq!(status_code(&err), "Aborted");

    // The NEW fence works: full cycle to completed.
    client
        .report_dispatch(ReportRequest {
            run_id: run_id.clone(),
            worker_id: worker_id.clone(),
            fence: second.fence,
            outcome: "running".into(),
        })
        .await
        .expect("new fence reports running");
    client
        .report_dispatch(ReportRequest {
            run_id: run_id.clone(),
            worker_id: worker_id.clone(),
            fence: second.fence,
            outcome: "completed".into(),
        })
        .await
        .expect("new fence reports completed");
    assert_eq!(run_state(&pg, &run).await, "completed");
}

// ADR-052: the run-level watchdog (the ADR-049 §3 follow-up). A
// heartbeating `running` worker survives; a dead one is interrupted
// (PSD §4 `running -> interrupted`), its lease is deleted in the same
// tx, and its old fence can no longer touch the run.
#[tokio::test(flavor = "multi_thread")]
async fn running_watchdog_heartbeat_survives_death_is_interrupted() {
    let Some(_) = pg_url() else {
        eprintln!("skip: LBAP_TEST_PG_URL not set");
        return;
    };
    let _lock = test_lock().await;
    let pg = open_pg().await;
    let issued = mint_all(&["w1"]);
    // Tiny claim TTL + fast loop: both watchdog branches are REAL here.
    let (endpoint, _server) =
        spawn_coordinator(pg.clone(), &issued, 150, Duration::from_millis(40)).await;
    let mut client = cluster::connect(endpoint, worker_client(&issued, "w1"))
        .await
        .expect("dial");
    let worker_id = enroll_with(&pg, &mut client, "w1").await;
    let mut stream = client
        .watch_dispatches(WatchRequest {
            worker_id: worker_id.clone(),
        })
        .await
        .expect("watch")
        .into_inner();

    let run = queue_run(&pg, "watchdog probe").await;
    let run_id = run.to_string();
    let a = next_assignment(&mut stream, "claim").await;
    assert_eq!(a.run_id, run_id);
    let fence = a.fence;
    client
        .report_dispatch(ReportRequest {
            run_id: run_id.clone(),
            worker_id: worker_id.clone(),
            fence,
            outcome: "running".into(),
        })
        .await
        .expect("running");

    // ALIVE: one heartbeat renews the run lease through the EXISTING
    // generic RenewLease wire call (no new RPC, fence NOT bumped);
    // several watchdog ticks later the run is STILL running.
    let renewed = client
        .renew_lease(FenceRequest {
            resource: format!("run:{run_id}"),
            worker_id: worker_id.clone(),
            fence,
            ttl_ms: 1_000,
        })
        .await
        .expect("renew")
        .into_inner();
    assert_eq!(renewed.fence, fence, "renewal keeps the fence");
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(
        run_state(&pg, &run).await,
        "running",
        "heartbeat keeps the run alive past the claim TTL"
    );

    // DEAD: no more heartbeats. The lease expires and the watchdog
    // interrupts the run and deletes the lease.
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(
        run_state(&pg, &run).await,
        "interrupted",
        "expired running lease -> interrupted (PSD §4)"
    );
    let lease_gone = tokio::task::spawn_blocking({
        let pg = pg.clone();
        let resource = format!("run:{run_id}");
        move || {
            storage_pg::PgStore::with_client_err(&pg, move |c| {
                Box::pin(async move {
                    let n: i64 = c
                        .query_one(
                            "SELECT COUNT(*) FROM cluster_leases WHERE resource = $1",
                            &[&resource],
                        )
                        .await
                        .map_err(|e| e.to_string())?
                        .try_get(0)
                        .map_err(|e| e.to_string())?;
                    Ok::<_, String>(n)
                })
            })
            .expect("lease count")
        }
    })
    .await
    .expect("join");
    assert_eq!(lease_gone, 0, "the watchdog deleted the lease in-tx");

    // The DEAD worker's old fence can no longer touch the run: the
    // terminal report is Aborted and the run stays interrupted
    // (terminal states absorb nothing).
    let err = client
        .report_dispatch(ReportRequest {
            run_id: run_id.clone(),
            worker_id: worker_id.clone(),
            fence,
            outcome: "completed".into(),
        })
        .await
        .expect_err("old fence after watchdog reclaim must fail");
    assert_eq!(status_code(&err), "Aborted");
    assert_eq!(run_state(&pg, &run).await, "interrupted");
}
