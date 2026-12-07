//! M4-02a parity suite: the cluster coordinator's lease plane on REAL
//! PostgreSQL (ADR-042). These are the crash-safety semantics: single-
//! use enrollment tokens, strictly monotonic fencing tokens from a
//! dedicated sequence, guard_fence as the side-effect gate, TTL expiry,
//! and drain refusal. Runs against `LBAP_TEST_PG_URL` (scripts/dev_pg.py
//! / CI postgres:16 service); honest skip without it.

use std::sync::{Mutex, MutexGuard, OnceLock};
use storage_pg::cluster::{
    ClusterError, ClusterStore, LeaseRow, WORKER_ACTIVE, WORKER_DRAINED, WORKER_DRAINING,
};
use storage_pg::PgStore;

fn pg_url() -> Option<String> {
    std::env::var("LBAP_TEST_PG_URL")
        .ok()
        .filter(|s| !s.is_empty())
}

fn test_lock() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let mutex = LOCK.get_or_init(|| Mutex::new(()));
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn open_pg() -> (MutexGuard<'static, ()>, PgStore) {
    let guard = test_lock();
    let url = pg_url().expect("caller checks LBAP_TEST_PG_URL");
    let pg = PgStore::connect(&url).expect("pg connect");
    pg.migrate().expect("pg migrate");
    pg.with_client(|c| {
        Box::pin(async move {
            c.batch_execute(
                "TRUNCATE cluster_enrollment_tokens, cluster_workers, cluster_leases;
                 ALTER SEQUENCE cluster_fence_seq RESTART WITH 1;",
            )
            .await
            .map_err(storage_pg::pg_err)?;
            Ok(())
        })
    })
    .expect("truncate cluster tables");
    (guard, pg)
}

fn enroll(pg: &PgStore, name: &str) -> (String, String) {
    let token = ClusterStore::create_enrollment_token(pg, 60_000).expect("token");
    let worker = ClusterStore::enroll_worker(
        pg,
        &token,
        name,
        &["chromium".to_string(), "linux".to_string()],
    )
    .expect("enroll");
    (worker.id.clone(), token)
}

#[test]
fn enrollment_tokens_are_single_use_and_workers_upsert_by_name() {
    let Some(_) = pg_url() else {
        eprintln!("SKIPPED (no LBAP_TEST_PG_URL)");
        return;
    };
    let (_guard, pg) = open_pg();

    let token = ClusterStore::create_enrollment_token(&pg, 60_000).expect("token");
    let w = ClusterStore::enroll_worker(&pg, &token, "linux-node-1", &["chromium".into()])
        .expect("first enroll must succeed");
    assert_eq!(w.status, WORKER_ACTIVE);
    assert_eq!(w.capabilities, vec!["chromium".to_string()]);
    assert_eq!(w.name, "linux-node-1");

    // The burned token refuses EVERY further use.
    let err = ClusterStore::enroll_worker(&pg, &token, "linux-node-2", &[])
        .expect_err("burned token must refuse");
    assert!(matches!(err, ClusterError::Enrollment), "{err}");

    // A second worker with a FRESH token joins cleanly.
    let token2 = ClusterStore::create_enrollment_token(&pg, 60_000).expect("token2");
    let w2 = ClusterStore::enroll_worker(&pg, &token2, "linux-node-2", &["chromium".into()])
        .expect("second worker");
    assert_ne!(w.id, w2.id, "distinct worker ids");

    // Re-enrolling the SAME name with a fresh token refreshes the row
    // (same id) — honest re-install semantics, no duplicate workers.
    let token3 = ClusterStore::create_enrollment_token(&pg, 60_000).expect("token3");
    let again = ClusterStore::enroll_worker(
        &pg,
        &token3,
        "linux-node-1",
        &["chromium", "repl"].map(String::from),
    )
    .expect("re-enroll same name");
    assert_eq!(again.id, w.id, "same name keeps the worker id");
    assert_eq!(again.capabilities.len(), 2, "capabilities refreshed");

    // Heartbeats stamp liveness; unknown workers are refused.
    let t1 = ClusterStore::heartbeat(&pg, &w.id).expect("heartbeat");
    let w_now = ClusterStore::get_worker(&pg, &w.id).expect("get").unwrap();
    assert!(w_now.last_seen_at >= t1 - 5 && w_now.last_seen_at <= t1 + 5);
    assert!(matches!(
        ClusterStore::heartbeat(&pg, "worker-nope").expect_err("unknown worker"),
        ClusterError::WorkerState(_)
    ));
}

#[test]
fn leases_fence_monotonically_and_refuse_live_holders() {
    let Some(_) = pg_url() else {
        eprintln!("SKIPPED (no LBAP_TEST_PG_URL)");
        return;
    };
    let (_guard, pg) = open_pg();
    let (a, _) = enroll(&pg, "worker-a");
    let (b, _) = enroll(&pg, "worker-b");

    // A acquires the free resource: fence 1 (sequence restarted per test).
    let l1 = ClusterStore::acquire_lease(&pg, "session:s1", &a, 60_000).expect("a acquire");
    assert_eq!(l1.fence, 1);
    assert_eq!(l1.owner, a);

    // B refuses while A holds it live.
    assert!(matches!(
        ClusterStore::acquire_lease(&pg, "session:s1", &b, 60_000)
            .expect_err("live holder refuses B"),
        ClusterError::InUse(_)
    ));

    // A's re-entrant acquire keeps the SAME fence (no bump — the
    // holder's outstanding side effects stay valid).
    let again = ClusterStore::acquire_lease(&pg, "session:s1", &a, 60_000).expect("re-entrant");
    assert_eq!(again.fence, l1.fence, "live holder keeps its fence");

    // A releases; B acquires: fence BUMPS to 2 — A's side-effect token
    // is now stale by construction.
    ClusterStore::release_lease(&pg, "session:s1", &a, l1.fence).expect("release");
    let l2 = ClusterStore::acquire_lease(&pg, "session:s1", &b, 60_000).expect("b acquire");
    assert!(
        l2.fence > l1.fence,
        "fence must bump on takeover: {} vs {}",
        l2.fence,
        l1.fence
    );

    // Stale holder A cannot release or renew what it no longer holds.
    assert!(matches!(
        ClusterStore::release_lease(&pg, "session:s1", &a, l1.fence).expect_err("stale release"),
        ClusterError::StaleFence { .. }
    ));
    assert!(matches!(
        ClusterStore::renew_lease(&pg, "session:s1", &a, l1.fence, 60_000)
            .expect_err("stale renew"),
        ClusterError::StaleFence { .. }
    ));

    // Many re-acquisitions keep the fence STRICTLY monotonic; the
    // current holder releases each round (owner tracked, honestly).
    let (mut last, mut holder) = (l2.fence, &b);
    for i in 0..8 {
        ClusterStore::release_lease(&pg, "session:s1", holder, last).expect("release loop");
        let next_holder = if i % 2 == 0 { &a } else { &b };
        let next = ClusterStore::acquire_lease(&pg, "session:s1", next_holder, 60_000)
            .expect("acquire loop");
        assert!(next.fence > last, "fence strictly increasing");
        last = next.fence;
        holder = next_holder;
    }
}

#[test]
fn ttl_expiry_and_guard_fence_refuse_stale_side_effects() {
    let Some(_) = pg_url() else {
        eprintln!("SKIPPED (no LBAP_TEST_PG_URL)");
        return;
    };
    let (_guard, pg) = open_pg();
    let (a, _) = enroll(&pg, "worker-a");
    let (b, _) = enroll(&pg, "worker-b");

    // THE crash-safety gate: A holds session:s1 with fence N; before
    // running a side effect it must pass guard_fence(N).
    let l1 = ClusterStore::acquire_lease(&pg, "session:s1", &a, 60_000).expect("a acquire");
    assert!(ClusterStore::guard_fence(&pg, "session:s1", l1.fence).expect("guard"));

    // TTL expiry: short lease, sleep past it — A did NOT release, it
    // just died. The lease expires by TTL; B takes over with a bumped
    // fence; A's stale fence is REFUSED for side effects (no duplicate
    // execution) while B's fresh fence passes.
    let short = ClusterStore::acquire_lease(&pg, "run:r-crash", &a, 900).expect("short lease");
    assert!(ClusterStore::guard_fence(&pg, "run:r-crash", short.fence).expect("guard alive"));
    std::thread::sleep(std::time::Duration::from_millis(1100));
    assert!(
        !ClusterStore::guard_fence(&pg, "run:r-crash", short.fence).expect("guard expired"),
        "expired lease must refuse side effects"
    );
    let taken = ClusterStore::acquire_lease(&pg, "run:r-crash", &b, 60_000)
        .expect("expired lease is reacquirable");
    assert!(taken.fence > short.fence, "fence bumps after expiry");
    assert!(
        !ClusterStore::guard_fence(&pg, "run:r-crash", short.fence).expect("guard stale"),
        "the crashed holder's fence must never pass again"
    );
    assert!(ClusterStore::guard_fence(&pg, "run:r-crash", taken.fence).expect("guard new"));

    // Renewal keeps the fence and extends expiry; only the recorded
    // holder at the recorded fence may renew.
    let renewed =
        ClusterStore::renew_lease(&pg, "session:s1", &a, l1.fence, 120_000).expect("renew");
    assert_eq!(renewed.fence, l1.fence, "renewal keeps the fence");
    assert!(renewed.expires_at > l1.expires_at, "expiry extended");
}

#[test]
fn drain_refuses_new_leases_and_completes() {
    let Some(_) = pg_url() else {
        eprintln!("SKIPPED (no LBAP_TEST_PG_URL)");
        return;
    };
    let (_guard, pg) = open_pg();
    let (a, _) = enroll(&pg, "worker-a");

    // A holds a lease, then starts draining.
    let l1 = ClusterStore::acquire_lease(&pg, "session:s-live", &a, 60_000).expect("acquire");
    let status = ClusterStore::drain(&pg, &a).expect("drain");
    assert_eq!(status, WORKER_DRAINING);

    // EXISTING lease still validates (drain lets current work finish).
    assert!(
        ClusterStore::guard_fence(&pg, "session:s-live", l1.fence).expect("guard during drain"),
        "drain must not kill in-flight leases"
    );
    // NEW leases are refused for the draining worker.
    assert!(matches!(
        ClusterStore::acquire_lease(&pg, "session:s-new", &a, 60_000)
            .expect_err("draining worker refuses new leases"),
        ClusterError::WorkerState(_)
    ));
    // Unknown / drained workers also refuse.
    assert!(matches!(
        ClusterStore::drain(&pg, "worker-nope").expect_err("unknown worker"),
        ClusterError::WorkerState(_)
    ));
    ClusterStore::release_lease(&pg, "session:s-live", &a, l1.fence).expect("release");
    ClusterStore::complete_drain(&pg, &a).expect("complete drain");
    let w = ClusterStore::get_worker(&pg, &a).expect("get").unwrap();
    assert_eq!(w.status, WORKER_DRAINED);
    // A drained worker is terminal: no leases, no re-drain.
    assert!(matches!(
        ClusterStore::acquire_lease(&pg, "session:s-new", &a, 60_000)
            .expect_err("drained worker refuses leases"),
        ClusterError::WorkerState(_)
    ));
    assert!(matches!(
        ClusterStore::drain(&pg, &a).expect_err("drained is terminal"),
        ClusterError::WorkerState(_)
    ));
}

#[test]
fn lease_shapes_and_diagnostics() {
    let Some(_) = pg_url() else {
        eprintln!("SKIPPED (no LBAP_TEST_PG_URL)");
        return;
    };
    let (_guard, pg) = open_pg();
    let (a, _) = enroll(&pg, "worker-a");
    assert!(ClusterStore::get_lease(&pg, "session:none")
        .expect("none")
        .is_none());
    let _l = ClusterStore::acquire_lease(&pg, "session:s1", &a, 60_000).expect("acquire");
    let got: LeaseRow = ClusterStore::get_lease(&pg, "session:s1")
        .expect("get")
        .unwrap();
    assert_eq!(got.owner, a);
}
