//! M4-01 parity suite: `storage-pg` must behave EXACTLY like the
//! SQLite stores (ADR-041). Runs against a REAL PostgreSQL when
//! `LBAP_TEST_PG_URL` is set (scripts/dev_pg.py boots one via the
//! pgserver wheel); otherwise it prints an honest skip.
//!
//! The tests share one private database, so they hold a process-global
//! lock and truncate the two tables at start — cargo runs integration
//! tests as threads, and the suites must not purge each other's rows.

use core_domain::{EventKind, LbapId, RunState};
use std::sync::{Mutex, MutexGuard, OnceLock};
use storage::RunStore;
use storage_pg::{PgEventStore, PgRunStore, PgStore};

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

/// Open the PG store, truncate the durable-core tables (under the
/// global test lock, held until process end), return it.
fn open_pg() -> (MutexGuard<'static, ()>, PgStore) {
    let guard = test_lock();
    let url = pg_url().expect("caller checks LBAP_TEST_PG_URL");
    let pg = PgStore::connect(&url).expect("pg connect");
    pg.migrate().expect("pg migrate");
    pg.with_client(|c| {
        Box::pin(async move {
            c.batch_execute("TRUNCATE runs, run_events;")
                .await
                .map_err(storage_pg::pg_err)?;
            Ok(())
        })
    })
    .expect("truncate");
    (guard, pg)
}

#[test]
fn migration_is_idempotent_and_records_versions() {
    let Some(url) = pg_url() else {
        eprintln!("SKIPPED (no LBAP_TEST_PG_URL)");
        return;
    };
    let _guard = test_lock();
    let pg = PgStore::connect(&url).expect("connect");
    // NOTE: sibling tests run in parallel and may have migrated first,
    // so "first call applies N" is inherently racy; the idempotence
    // contract is: recorded versions == embedded migrations AND a
    // second call applies NOTHING.
    let second = pg.migrate().expect("second migrate");
    assert!(
        second.is_empty(),
        "re-running migrate applies NOTHING new: {second:?}"
    );
    let versions: Vec<i64> = pg
        .with_client(|c| {
            Box::pin(async move {
                let rows = c
                    .query(
                        "SELECT version FROM schema_migrations ORDER BY version",
                        &[],
                    )
                    .await
                    .map_err(storage_pg::pg_err)?;
                Ok(rows.iter().map(|r| r.get::<_, i64>(0)).collect())
            })
        })
        .expect("versions query");
    assert_eq!(
        versions.len(),
        storage_pg::schema::MIGRATIONS.len(),
        "every embedded migration is recorded: {versions:?}"
    );
}

#[test]
fn create_or_get_and_transitions_parity() {
    let Some(_) = pg_url() else {
        eprintln!("SKIPPED (no LBAP_TEST_PG_URL)");
        return;
    };
    let (_guard, pg) = open_pg();
    let sqlite = storage::Db::open_in_memory().expect("sqlite");
    let project = LbapId::generate();
    let session = LbapId::generate();

    // ---- idempotent create-or-get on BOTH engines ----
    let sq_first = RunStore::create(&sqlite, project, session, Some("job-1")).expect("create");
    assert!(sq_first.created, "sqlite first insert must create");
    let pg_first = PgRunStore::create(&pg, project, session, Some("job-1")).expect("create");
    assert!(pg_first.created, "pg first insert must create");
    let sq_again = RunStore::create(&sqlite, project, session, Some("job-1")).expect("again");
    assert!(!sq_again.created, "sqlite duplicate key create-or-get");
    let pg_again = PgRunStore::create(&pg, project, session, Some("job-1")).expect("again");
    assert!(!pg_again.created, "pg duplicate key create-or-get");
    assert_eq!(
        pg_again.record.id, pg_first.record.id,
        "pg returns the EXISTING row"
    );

    // ---- graph-checked transitions: legal on both, ILLEGAL refused ----
    // PSD §4 graph: created -> validating -> queued -> ... (there is NO
    // created -> queued edge — that was caught by the parity suite).
    let run_sq = sq_first.record.id;
    let run_pg = pg_first.record.id;
    let sq_legal = RunStore::transition(&sqlite, run_sq, RunState::Validating)
        .and_then(|_| RunStore::transition(&sqlite, run_sq, RunState::Queued))
        .expect("sqlite legal walk");
    let pg_legal = PgRunStore::transition(&pg, run_pg, RunState::Validating)
        .and_then(|_| PgRunStore::transition(&pg, run_pg, RunState::Queued))
        .expect("pg legal walk");
    assert_eq!(sq_legal.run_status, RunState::Queued);
    assert_eq!(pg_legal.run_status, RunState::Queued);
    assert!(!pg_legal.is_done);
    // Illegal: queued -> queued is outside the graph — BOTH refuse.
    let sq_bad = RunStore::transition(&sqlite, run_sq, RunState::Queued);
    let pg_bad = PgRunStore::transition(&pg, run_pg, RunState::Queued);
    assert!(sq_bad.is_err(), "sqlite must refuse illegal transition");
    assert!(pg_bad.is_err(), "pg must refuse illegal transition");
    // Terminal: queued -> cancelled; is_done flips on both.
    let sq_done = RunStore::transition(&sqlite, run_sq, RunState::Cancelled).expect("sq terminal");
    let pg_done = PgRunStore::transition(&pg, run_pg, RunState::Cancelled).expect("pg terminal");
    assert!(sq_done.is_done);
    assert!(pg_done.is_done);
    // created -> completed directly is refused (never connected).
    let direct = PgRunStore::create(&pg, project, session, Some("job-2"))
        .expect("create")
        .record;
    assert!(
        PgRunStore::transition(&pg, direct.id, RunState::Completed).is_err(),
        "created -> completed is not a legal edge"
    );
}

#[test]
fn result_setters_and_skills_parity() {
    let Some(_) = pg_url() else {
        eprintln!("SKIPPED (no LBAP_TEST_PG_URL)");
        return;
    };
    let (_guard, pg) = open_pg();
    let project = LbapId::generate();
    let session = LbapId::generate();
    let run = PgRunStore::create(&pg, project, session, None)
        .expect("create")
        .record
        .id;

    // is_successful stays None until the judge rules (PSD §4).
    assert_eq!(
        PgRunStore::get(&pg, run)
            .expect("get")
            .unwrap()
            .is_successful,
        None
    );
    PgRunStore::set_model(&pg, run, "qwen3-8b").expect("model");
    PgRunStore::set_task(&pg, run, "summarize the ledger").expect("task");
    PgRunStore::set_final_result(&pg, run, Some("done: 42")).expect("final");
    PgRunStore::set_structured_output(&pg, run, Some(serde_json::json!({"total": 42})))
        .expect("structured");
    PgRunStore::set_judgement(&pg, run, Some(serde_json::json!({"verdict": "pass"})))
        .expect("judgement");
    PgRunStore::set_usage(
        &pg,
        run,
        Some(serde_json::json!({"prompt": 100, "completion": 7})),
    )
    .expect("usage");
    PgRunStore::set_skills(&pg, run, &["web_search".into(), "summarize".into()]).expect("skills");

    let row = PgRunStore::get(&pg, run).expect("get").unwrap();
    assert_eq!(row.model.as_deref(), Some("qwen3-8b"));
    assert_eq!(row.task.as_deref(), Some("summarize the ledger"));
    assert_eq!(row.final_result.as_deref(), Some("done: 42"));
    assert_eq!(
        row.structured_output,
        Some(serde_json::json!({"total": 42}))
    );
    assert_eq!(row.judgement, Some(serde_json::json!({"verdict": "pass"})));
    assert_eq!(
        row.usage,
        Some(serde_json::json!({"prompt": 100, "completion": 7}))
    );
    assert_eq!(row.is_successful, None, "independent setter untouched");
    assert_eq!(row.run_status, RunState::Created, "status untouched");
    assert_eq!(
        PgRunStore::skills(&pg, run).expect("skills"),
        Some(vec!["web_search".to_string(), "summarize".to_string()])
    );
    // The judge ruling lands separately — never collapsing the graph.
    PgRunStore::set_is_successful(&pg, run, Some(true)).expect("judge");
    let row = PgRunStore::get(&pg, run).expect("get").unwrap();
    assert_eq!(row.is_successful, Some(true));
    assert_eq!(row.run_status, RunState::Created, "never collapsed");
}

#[test]
fn event_stream_parity_and_canary_scrub_reaches_pg() {
    let Some(_) = pg_url() else {
        eprintln!("SKIPPED (no LBAP_TEST_PG_URL)");
        return;
    };
    let (_guard, pg) = open_pg();
    let project = LbapId::generate();
    let session = LbapId::generate();
    let run = PgRunStore::create(&pg, project, session, None)
        .expect("create")
        .record
        .id;

    // Install a canary redactor (boot wiring does this from the vault;
    // here directly, to prove the PG append path scrubs EXACTLY like
    // the SQLite append path).
    let canary_value = "PG-PARITY-CANARY-3f9c1d2e4b5a";
    let redactor =
        secrets_vault::CanaryRedactor::new(&[canary_value.to_string()]).expect("redactor");
    storage::redaction::install(redactor);

    let leaked = serde_json::json!({
        "note": "accidental credential paste",
        "secret": canary_value,
    });
    let env1 =
        PgEventStore::append_for_run(&pg, run, EventKind::RunCreated, leaked).expect("append 1");
    assert_eq!(env1.sequence, 1);
    let env2 = PgEventStore::append_for_run(
        &pg,
        run,
        EventKind::RunStateChanged,
        serde_json::json!({"to": "queued"}),
    )
    .expect("append 2");
    assert_eq!(env2.sequence, 2, "per-run sequences increment");
    assert_eq!(env2.kind, EventKind::RunStateChanged);

    let events = PgEventStore::list_for_run(&pg, run).expect("list");
    assert_eq!(events.len(), 2, "both events are durable");

    // THE PARITY POINT — the DURABLE BYTES, read back via a direct
    // SELECT of the TEXT column (what a forensic export reads). The
    // envelopes returned by append carry the CALLER's original payload
    // (same as SQLite), so only the raw column is the truth here.
    let raw: Vec<String> = pg
        .with_client(|c| {
            Box::pin(async move {
                let rows = c
                    .query("SELECT payload_json FROM run_events ORDER BY sequence", &[])
                    .await
                    .map_err(storage_pg::pg_err)?;
                Ok(rows.iter().map(|r| r.get::<_, String>(0)).collect())
            })
        })
        .expect("raw scan");
    assert_eq!(raw.len(), 2);
    assert!(
        raw.iter().all(|s| !s.contains(canary_value)),
        "canary leaked into PostgreSQL: {raw:?}"
    );
    assert!(
        raw[0].contains("[REDACTED:lbap-canary]"),
        "scrubbed placeholder expected in durable bytes, got: {}",
        raw[0]
    );
    assert!(
        raw[1].contains("queued"),
        "clean payload passes through: {}",
        raw[1]
    );
}

#[test]
fn zdr_purge_parity() {
    let Some(_) = pg_url() else {
        eprintln!("SKIPPED (no LBAP_TEST_PG_URL)");
        return;
    };
    let (_guard, pg) = open_pg();
    let project = LbapId::generate();
    let session = LbapId::generate();
    let run = PgRunStore::create(&pg, project, session, Some("purge-me"))
        .expect("create")
        .record
        .id;
    PgEventStore::append_for_run(&pg, run, EventKind::RunCreated, serde_json::json!({"x": 1}))
        .expect("append");

    let deleted = PgRunStore::zdr_purge(&pg, run).expect("purge");
    assert_eq!(deleted, 1);
    assert!(PgRunStore::get(&pg, run).expect("get").is_none());
    assert!(
        PgEventStore::list_for_run(&pg, run)
            .expect("events")
            .is_empty(),
        "events deleted with the run"
    );
    pg.zdr_maintenance().expect("vacuum");
    // create-or-get after purge: the idempotency row is gone too.
    let again = PgRunStore::create(&pg, project, session, Some("purge-me")).expect("recreate");
    assert!(again.created, "purged idempotency key must free the slot");
}

#[test]
fn list_scoping_and_limit_parity() {
    let Some(_) = pg_url() else {
        eprintln!("SKIPPED (no LBAP_TEST_PG_URL)");
        return;
    };
    let (_guard, pg) = open_pg();
    let project = LbapId::generate();
    let session = LbapId::generate();
    let mut ids = Vec::new();
    for i in 0..3 {
        let c = PgRunStore::create(&pg, project, session, Some(&format!("k{i}"))).expect("create");
        ids.push(c.record.id);
    }
    let listed = PgRunStore::list(&pg, Some(&project), 2).expect("list");
    assert_eq!(listed.len(), 2, "limit clamps result count");
    let all = PgRunStore::list(&pg, Some(&project), 10).expect("list");
    assert_eq!(all.len(), 3);
    let listed_ids: std::collections::HashSet<LbapId> = listed.iter().map(|r| r.id).collect();
    assert!(
        listed_ids.iter().all(|id| ids.contains(id)),
        "listed rows belong to this project"
    );
    let other = PgRunStore::list(&pg, Some(&LbapId::generate()), 10).expect("list");
    assert!(other.is_empty(), "project scoping filters rows");
}
