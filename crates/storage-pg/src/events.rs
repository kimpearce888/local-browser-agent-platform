//! `PgEventStore` — the PostgreSQL twin of `storage::events::EventStore`
//! (ADR-041). The append path applies the process-global canary
//! redaction scrub (`storage::redaction::scrub`) BEFORE the payload
//! becomes durable, exactly like the SQLite store — a leaked secret
//! never reaches PostgreSQL either.

use crate::{pg_err, PgStore};
use core_domain::{EventEnvelope, EventKind, LbapId};
use storage::StorageError;

/// Append one event to a run's durable stream. The sequence is
/// `MAX(sequence)+1` per run (the PRIMARY KEY (run_id, sequence)
/// enforces append-only order, mirroring SQLite).
pub fn append_for_run(
    db: &PgStore,
    run_id: LbapId,
    kind: EventKind,
    payload_json: serde_json::Value,
) -> Result<EventEnvelope, StorageError> {
    let kind_str = serde_json::to_string(&kind)
        .map_err(|e| StorageError::Invariant(format!("kind serialization: {e}")))?;
    let payload_str = serde_json::to_string(&payload_json)
        .map_err(|e| StorageError::Invariant(format!("payload serialization: {e}")))?;
    // ADR-035: the canary redactor scrubs the payload BEFORE it
    // becomes durable — identical to the SQLite append path.
    let (payload_str, _hits) = storage::redaction::scrub(&payload_str);
    let run = run_id.to_string();
    db.with_client(move |c| {
        Box::pin(async move {
            // Serialize the max+1 computation per run through a
            // transaction; the PK (run_id, sequence) is the final guard.
            c.batch_execute("BEGIN").await.map_err(pg_err)?;
            let next: i64 = c
                .query_one(
                    "SELECT COALESCE(MAX(sequence), 0) + 1 FROM run_events WHERE run_id = $1",
                    &[&run],
                )
                .await
                .map_err(pg_err)?
                .get(0);
            let occurred_at = chrono::Utc::now().to_rfc3339();
            c.execute(
                "INSERT INTO run_events (run_id, sequence, occurred_at, kind, payload_json)
                 VALUES ($1, $2, $3, $4, $5)",
                &[&run, &next, &occurred_at, &kind_str, &payload_str],
            )
            .await
            .map_err(pg_err)?;
            c.batch_execute("COMMIT").await.map_err(pg_err)?;
            Ok(EventEnvelope {
                run_id,
                sequence: next,
                occurred_at: chrono::DateTime::parse_from_rfc3339(&occurred_at)
                    .map_err(|e| StorageError::Invariant(format!("timestamp: {e}")))?
                    .with_timezone(&chrono::Utc),
                kind,
                payload_json,
            })
        })
    })
}

/// List a run's events in sequence order.
pub fn list_for_run(db: &PgStore, run_id: LbapId) -> Result<Vec<EventEnvelope>, StorageError> {
    let run = run_id.to_string();
    db.with_client(move |c| {
        Box::pin(async move {
            let rows = c
                .query(
                    "SELECT run_id, sequence, occurred_at, kind, payload_json
                     FROM run_events WHERE run_id = $1 ORDER BY sequence ASC",
                    &[&run],
                )
                .await
                .map_err(pg_err)?;
            let mut out = Vec::with_capacity(rows.len());
            for row in &rows {
                let run_id_str: String = row.try_get(0).map_err(pg_err)?;
                let sequence: i64 = row.try_get(1).map_err(pg_err)?;
                let occurred_at: String = row.try_get(2).map_err(pg_err)?;
                let kind_str: String = row.try_get(3).map_err(pg_err)?;
                let payload_str: String = row.try_get(4).map_err(pg_err)?;
                let kind: EventKind = serde_json::from_str(&kind_str)
                    .map_err(|e| StorageError::Invariant(format!("kind json: {e}")))?;
                let payload_json: serde_json::Value = serde_json::from_str(&payload_str)
                    .map_err(|e| StorageError::Invariant(format!("payload json: {e}")))?;
                out.push(EventEnvelope {
                    run_id: LbapId::parse(&run_id_str)
                        .map_err(|e| StorageError::Invariant(format!("run id: {e}")))?,
                    sequence,
                    occurred_at: chrono::DateTime::parse_from_rfc3339(&occurred_at)
                        .map_err(|e| StorageError::Invariant(format!("timestamp: {e}")))?
                        .with_timezone(&chrono::Utc),
                    kind,
                    payload_json,
                });
            }
            Ok(out)
        })
    })
}

/// Namespace twin of `storage::events::EventStore`.
pub struct PgEventStore;

impl PgEventStore {
    pub fn append_for_run(
        db: &PgStore,
        run_id: LbapId,
        kind: EventKind,
        payload_json: serde_json::Value,
    ) -> Result<EventEnvelope, StorageError> {
        append_for_run(db, run_id, kind, payload_json)
    }

    pub fn list_for_run(db: &PgStore, run_id: LbapId) -> Result<Vec<EventEnvelope>, StorageError> {
        list_for_run(db, run_id)
    }
}
