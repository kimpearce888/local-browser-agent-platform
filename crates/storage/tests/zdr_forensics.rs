//! ZDR FORENSIC re-verification (PSD §3.4 / M3-08 acceptance gate):
//! the API facts (`PRAGMA` counters, wal_checkpoint reports) prove the
//! MECHANISM; this test proves the OUTCOME on the raw bytes.
//!
//! Method — the same one a forensic examiner would run:
//! 1. put a unique secret byte sequence into a run's event payload;
//! 2. POSITIVE CONTROL: checkpoint the WAL and scan the raw database
//!    file — the secret MUST be found (otherwise the scanner is
//!    useless and any later "clean" verdict is meaningless);
//! 3. run the ZDR purge (`RunStore::zdr_purge`: DELETE row + events +
//!    `wal_checkpoint(TRUNCATE)` + `VACUUM`) and the ZDR maintenance
//!    pass (`storage::zdr::maintenance`);
//! 4. scan EVERY file in the database directory again (db, -wal,
//!    -shm, anything) — the secret must be UNRECOVERABLE, i.e. zero
//!    byte-level hits;
//! 5. temp-file hygiene: only `.tmp` / `.part` files are swept from
//!    the temp root, real artifacts are never touched.

use core_domain::{EventKind, LbapId};
use storage::runs::RunStore;
use storage::{Db, EventStore};

/// A unique, findable secret — high-entropy, never appears in sqlite
/// internals by accident.
const SECRET: &str = "ZDR-FORENSIC-CANARY-9f31b2c7a54d4e0e8d2c1f6a7b8e4d5c";

fn scan_dir_for(path: &std::path::Path, needle: &str) -> Vec<std::path::PathBuf> {
    let needle = needle.as_bytes();
    let mut hits = Vec::new();
    if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file() {
                if let Ok(bytes) = std::fs::read(&p) {
                    if bytes.windows(needle.len()).any(|w| w == needle) {
                        hits.push(p);
                    }
                }
            }
        }
    }
    hits
}

#[test]
fn zdr_purge_and_maintenance_leave_the_secret_unrecoverable_from_raw_bytes() {
    let dir = tempfile::tempdir().expect("tmpdir");
    let db_path = dir.path().join("forensic.sqlite");
    let db = Db::open(&db_path).expect("db");

    let project = LbapId::generate();
    let session = LbapId::generate();
    let run = RunStore::create(&db, project, session, Some("forensic-run"))
        .expect("create")
        .record
        .id;

    // The secret rides in an event payload — exactly where agent
    // telemetry would leave something that must not survive.
    EventStore::append_for_run(
        &db,
        run,
        EventKind::RunCreated,
        serde_json::json!({
            "note": "leaked credential exercise",
            "secret": SECRET,
        }),
    )
    .expect("append");
    // And again in the run row itself (task text).
    RunStore::set_task(&db, run, &format!("summarize {SECRET}")).expect("task");

    // ---- POSITIVE CONTROL -------------------------------------------------
    // Force the WAL into the main file, then scan: the scanner MUST
    // find the secret, or every later "clean" verdict is worthless.
    db.with_conn(|conn| {
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .map_err(storage::StorageError::from)
    })
    .expect("checkpoint");
    let control_hits = scan_dir_for(dir.path(), SECRET);
    assert!(
        !control_hits.is_empty(),
        "POSITIVE CONTROL FAILED: the secret is not findable in the raw \
         db files, so this test could never detect a leak"
    );
    assert!(
        control_hits.iter().all(|p| p.starts_with(dir.path())),
        "hits must be inside the db dir"
    );

    // ---- ZDR PURGE + MAINTENANCE ------------------------------------------
    let purged = RunStore::zdr_purge(&db, run).expect("purge");
    assert_eq!(purged, 1, "the run row is deleted");
    let report = storage::zdr::maintenance(&db, Some(dir.path())).expect("maintenance");
    assert!(report.vacuumed, "VACUUM must run");
    assert_eq!(report.freelist_count, 0, "freelist must be empty");
    assert_eq!(report.checkpoint_busy, 0, "checkpoint must not be busy");
    // The run is gone from the API surface too.
    assert!(RunStore::get(&db, run).expect("get").is_none());

    // ---- FORENSIC VERDICT --------------------------------------------------
    let hits = scan_dir_for(dir.path(), SECRET);
    assert!(
        hits.is_empty(),
        "ZDR FAILED: the secret is still recoverable from {hits:?}"
    );
    // Also check the two run-level identifiers are gone from raw bytes
    // (row content, not just the payload).
    let run_bytes = run.to_string();
    assert!(
        scan_dir_for(dir.path(), &run_bytes).is_empty(),
        "the purged run id must not survive in raw bytes either"
    );
}

#[test]
fn zdr_temp_file_hygiene_sweeps_only_tmp_and_part_files() {
    let dir = tempfile::tempdir().expect("tmpdir");
    let temp_root = dir.path().join("export-root");
    std::fs::create_dir_all(&temp_root).expect("mkdir");
    std::fs::write(temp_root.join("artifact.csv"), "keep,me").expect("real file");
    std::fs::write(temp_root.join("partial.part"), "sweep me").expect("part");
    std::fs::write(temp_root.join("staging.tmp"), "sweep me").expect("tmp");
    std::fs::write(temp_root.join("important.db"), "keep").expect("real db");

    let removed = storage::zdr::remove_temp_files(&temp_root);
    assert_eq!(removed, 2, "only .tmp/.part are swept");
    assert!(temp_root.join("artifact.csv").exists());
    assert!(temp_root.join("important.db").exists());
    assert!(!temp_root.join("partial.part").exists());
    assert!(!temp_root.join("staging.tmp").exists());
}
