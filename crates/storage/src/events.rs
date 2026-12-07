//! Durable event log: append-only `run_events` with transactional monotonic
//! sequences, plus the ZDR secure purge routine (PSD §3.4).

use core_domain::{EventEnvelope, EventKind};
use rusqlite::Connection;

use crate::engine::{Db, StorageError};

/// Append-only durable event store for run supervision.
pub struct EventStore;

impl EventStore {
    /// Append one event to an explicit run.
    pub fn append_for_run(
        db: &Db,
        run_id: core_domain::LbapId,
        kind: EventKind,
        payload_json: serde_json::Value,
    ) -> Result<EventEnvelope, StorageError> {
        let run_id_str = run_id.to_string();
        let kind_str = serde_json::to_string(&kind)
            .map_err(|e| StorageError::Invariant(format!("kind serialization: {e}")))?;
        // kind_str keeps the JSON string form ("run_state_changed", quotes
        // included) so reads deserialize it directly.
        let payload_str = serde_json::to_string(&payload_json)
            .map_err(|e| StorageError::Invariant(format!("payload serialization: {e}")))?;
        db.with_conn(|conn| {
            conn.execute_batch("BEGIN IMMEDIATE;")?;
            let insert = append_inner(conn, &run_id_str, &kind_str, &payload_str);
            match insert {
                Ok((sequence, occurred_at)) => {
                    conn.execute_batch("COMMIT;")?;
                    Ok(EventEnvelope {
                        run_id,
                        sequence,
                        occurred_at: chrono::DateTime::parse_from_rfc3339(&occurred_at)
                            .map_err(|e| StorageError::Invariant(format!("timestamp: {e}")))?
                            .with_timezone(&chrono::Utc),
                        kind,
                        payload_json,
                    })
                }
                Err(e) => {
                    let _ = conn.execute_batch("ROLLBACK;");
                    Err(e)
                }
            }
        })
    }

    /// List all events of a run in sequence order.
    pub fn list_for_run(
        db: &Db,
        run_id: core_domain::LbapId,
    ) -> Result<Vec<EventEnvelope>, StorageError> {
        let run_id_str = run_id.to_string();
        db.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT run_id, sequence, occurred_at, kind, payload_json
                 FROM run_events WHERE run_id = ?1 ORDER BY sequence ASC",
            )?;
            let rows = stmt.query_map([&run_id_str], row_to_envelope)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(StorageError::from)
        })
    }

    /// ZDR secure purge of one run's events, then WAL checkpoint (TRUNCATE) +
    /// VACUUM so deleted rows cannot survive in free pages or the WAL.
    pub fn zdr_purge_run(db: &Db, run_id: core_domain::LbapId) -> Result<usize, StorageError> {
        let run_id_str = run_id.to_string();
        db.with_conn(|conn| {
            let deleted =
                conn.execute("DELETE FROM run_events WHERE run_id = ?1", [&run_id_str])?;
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;")?;
            Ok(deleted)
        })
    }
}

fn append_inner(
    conn: &Connection,
    run_id: &str,
    kind: &str,
    payload_json: &str,
) -> Result<(i64, String), StorageError> {
    // ADR-035: the process-global canary redactor scrubs the payload
    // BEFORE it becomes durable — a leaked secret never reaches SQLite,
    // and the hit counter records the leak attempt.
    let (payload_json, _hits) = crate::redaction::scrub(payload_json);
    let next: i64 = conn.query_row(
        "SELECT COALESCE(MAX(sequence), 0) + 1 FROM run_events WHERE run_id = ?1",
        [run_id],
        |r| r.get(0),
    )?;
    let occurred_at = chrono::Utc::now().to_rfc3339();
    conn.execute(
        "INSERT INTO run_events (run_id, sequence, occurred_at, kind, payload_json)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        rusqlite::params![run_id, next, occurred_at, kind, payload_json],
    )?;
    Ok((next, occurred_at))
}

fn row_to_envelope(row: &rusqlite::Row<'_>) -> Result<EventEnvelope, rusqlite::Error> {
    let run_id_str: String = row.get(0)?;
    let sequence: i64 = row.get(1)?;
    let occurred_at: String = row.get(2)?;
    let kind_str: String = row.get(3)?;
    let payload_str: String = row.get(4)?;
    let run_id = core_domain::LbapId::parse(&run_id_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let kind: EventKind = serde_json::from_str(&kind_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let payload_json: serde_json::Value = serde_json::from_str(&payload_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let occurred_at = chrono::DateTime::parse_from_rfc3339(&occurred_at)
        .map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, Box::new(e))
        })?
        .with_timezone(&chrono::Utc);
    Ok(EventEnvelope {
        run_id,
        sequence,
        occurred_at,
        kind,
        payload_json,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn db() -> Db {
        Db::open_in_memory().expect("db")
    }

    #[test]
    fn sequences_are_gapless_and_monotonic() {
        let db = db();
        let run = core_domain::LbapId::generate();
        let mut last = 0;
        for i in 1..=5 {
            let env =
                EventStore::append_for_run(&db, run, EventKind::RunStateChanged, json!({"i": i}))
                    .expect("append");
            assert_eq!(env.sequence, i, "sequences must be 1,2,3,… with no gaps");
            last = env.sequence;
        }
        assert_eq!(last, 5);
        let list = EventStore::list_for_run(&db, run).expect("list");
        assert_eq!(list.len(), 5);
        assert!(list.windows(2).all(|w| w[0].sequence < w[1].sequence));
    }

    #[test]
    fn other_runs_are_not_affected_by_sequence_counter() {
        let db = db();
        let a = core_domain::LbapId::generate();
        let b = core_domain::LbapId::generate();
        EventStore::append_for_run(&db, a, EventKind::RunCreated, json!({})).expect("a1");
        EventStore::append_for_run(&db, a, EventKind::RunCreated, json!({})).expect("a2");
        let b1 = EventStore::append_for_run(&db, b, EventKind::RunCreated, json!({})).expect("b1");
        assert_eq!(b1.sequence, 1, "each run owns its own sequence");
    }

    #[test]
    fn zdr_purge_removes_every_row_of_the_run() {
        let db = db();
        let run = core_domain::LbapId::generate();
        for i in 1..=3 {
            EventStore::append_for_run(&db, run, EventKind::RunOutputItem, json!({"i": i}))
                .expect("append");
        }
        let deleted = EventStore::zdr_purge_run(&db, run).expect("purge");
        assert_eq!(deleted, 3);
        assert!(EventStore::list_for_run(&db, run).expect("list").is_empty());
        // secure_delete + VACUUM: reuse the sequence counter -> next event is 1 again.
        let env = EventStore::append_for_run(&db, run, EventKind::RunCreated, json!({}))
            .expect("re-append");
        assert_eq!(env.sequence, 1);
    }

    #[test]
    fn purge_of_unknown_run_is_zero_deletes() {
        let db = db();
        let n = EventStore::zdr_purge_run(&db, core_domain::LbapId::generate()).expect("purge");
        assert_eq!(n, 0);
    }
}
