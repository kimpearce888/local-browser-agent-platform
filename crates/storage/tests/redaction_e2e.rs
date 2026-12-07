//! M3-03 (ADR-035) integration e2e: a canary planted in an event payload
//! must NEVER reach the durable SQLite file — asserted at the BYTE level
//! on the DB file, not just through the read API.

use core_domain::{EventKind, LbapId};
use secrets_vault::CanaryRedactor;
use std::sync::Arc;
use storage::{redaction, Db, EventStore};

#[test]
fn canary_never_reaches_the_durable_db_file() {
    let canary = format!("leak-canary-{}-7f3a", std::process::id());
    let redactor = CanaryRedactor::new(std::slice::from_ref(&canary)).expect("redactor");
    redaction::install(Arc::clone(&redactor));

    let dir = tempfile::tempdir().expect("tmpdir");
    let db_path = dir.path().join("control_plane.sqlite");
    let db = Db::open(&db_path).expect("file db");
    let run_id = LbapId::generate();

    // The payload pretends to be scraped page text containing the canary.
    let payload =
        format!(r#"{{"kind":"page_text","text":"login ok, leaked token {canary} in body"}}"#);
    let payload_value: serde_json::Value = serde_json::from_str(&payload).expect("payload json");
    EventStore::append_for_run(&db, run_id, EventKind::RunOutputItem, payload_value)
        .expect("append");

    // Through the read API: scrubbed.
    let events = EventStore::list_for_run(&db, run_id).expect("list");
    assert_eq!(events.len(), 1);
    let stored = events[0].payload_json.to_string();
    assert!(
        !stored.contains(&canary),
        "read API returned the canary: {stored}"
    );
    assert!(stored.contains("[REDACTED:lbap-canary]"), "{stored}");

    // Byte level: the SQLite file itself must not contain the canary.
    let bytes = std::fs::read(&db_path).expect("db bytes");
    let needle = canary.as_bytes();
    let found = bytes.windows(needle.len()).any(|w| w == needle);
    assert!(
        !found,
        "the canary is IN the durable DB file — redaction failed"
    );

    // Hit counter recorded the leak attempt even though the value is gone.
    assert_eq!(redactor.hits(), 1);

    // WAL frames must not carry it either (a checkpoint may not have run,
    // so the -wal file is part of the durable surface).
    let wal_path = dir.path().join("control_plane.sqlite-wal");
    if let Ok(wal) = std::fs::read(&wal_path) {
        let in_wal = wal.windows(needle.len()).any(|w| w == needle);
        assert!(!in_wal, "the canary is IN the WAL — redaction failed");
    }
}
