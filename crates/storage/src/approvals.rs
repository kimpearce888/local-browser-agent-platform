//! Approval persistence (PSD §3.4 line 46 / M3-04, ADR-037).
//!
//! One row per human-approval request. The row stores the ACTION DIGEST
//! (policy-security::approvals) plus the full payload for the audit
//! trail; the lifecycle `pending → granted → consumed` (or `→ denied`,
//! terminal) is enforced ATOMICALLY at consume time: the UPDATE matches
//! `status = 'granted'` only, and a rows-affected count of 0 means a
//! concurrent consumer, a denial, or a replay won the row — the caller
//! refuses. That is the double-submit prevention.

use rusqlite::OptionalExtension;

use crate::engine::{Db, StorageError};

/// One approval request row (value-free view: the payload is audit
/// material, returned only to the grant/consume caller of record).
#[derive(Debug, Clone, serde::Serialize)]
pub struct ApprovalRow {
    pub id: String,
    pub run_id: String,
    pub session_id: Option<String>,
    pub action_kind: String,
    pub action_digest: String,
    pub payload_json: String,
    pub reasons_json: String,
    pub status: String,
    pub created_at: String,
    pub decided_at: Option<String>,
    pub consumed_at: Option<String>,
}

fn row_from(row: &rusqlite::Row<'_>) -> rusqlite::Result<ApprovalRow> {
    Ok(ApprovalRow {
        id: row.get("id")?,
        run_id: row.get("run_id")?,
        session_id: row.get("session_id")?,
        action_kind: row.get("action_kind")?,
        action_digest: row.get("action_digest")?,
        payload_json: row.get("payload_json")?,
        reasons_json: row.get("reasons_json")?,
        status: row.get("status")?,
        created_at: row.get("created_at")?,
        decided_at: row.get("decided_at")?,
        consumed_at: row.get("consumed_at")?,
    })
}

/// Result of an atomic consume: `consumed = false` means the row was not
/// in `granted` (denied, pending, already consumed, or unknown id) — the
/// caller MUST refuse and surface which, via a fresh `get`.
pub struct ConsumeOutcome {
    pub consumed: bool,
}

/// Everything `create` needs — keeps the function signature under
/// clippy's argument limit and reads well at call sites.
pub struct NewApproval<'a> {
    pub id: &'a str,
    pub run_id: &'a str,
    pub session_id: Option<&'a str>,
    pub action_kind: &'a str,
    pub action_digest: &'a str,
    pub payload_json: &'a str,
    pub reasons_json: &'a str,
    pub status: &'a str,
}

pub struct ApprovalStore;

impl ApprovalStore {
    /// Record a new pending approval (or an auto decision for the audit
    /// trail — status `pending` is the only human-facing starting state;
    /// auto-decisions are recorded with kind/status so the trail is
    /// complete).
    pub fn create(db: &Db, a: NewApproval<'_>) -> Result<ApprovalRow, StorageError> {
        let now = chrono::Utc::now().to_rfc3339();
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO approvals (id, run_id, session_id, action_kind, action_digest,
                    payload_json, reasons_json, status, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                rusqlite::params![
                    a.id,
                    a.run_id,
                    a.session_id,
                    a.action_kind,
                    a.action_digest,
                    a.payload_json,
                    a.reasons_json,
                    a.status,
                    now
                ],
            )
            .map_err(|e| StorageError::Invariant(format!("approval insert: {e}")))?;
            // Read back INSIDE the same guard: Db's mutex is
            // non-reentrant, so calling Self::get here would deadlock
            // (caught by CI hanging, see memory/pitfalls).
            conn.query_row(
                "SELECT id, run_id, session_id, action_kind, action_digest, payload_json,
                        reasons_json, status, created_at, decided_at, consumed_at
                 FROM approvals WHERE id = ?1",
                [a.id],
                row_from,
            )
            .optional()
            .map_err(|e| StorageError::Invariant(format!("approval insert readback: {e}")))?
            .ok_or_else(|| {
                StorageError::Invariant("approval row vanished after insert".to_string())
            })
        })
    }

    pub fn get(db: &Db, id: &str) -> Result<Option<ApprovalRow>, StorageError> {
        db.with_conn(|conn| {
            conn.query_row(
                "SELECT id, run_id, session_id, action_kind, action_digest, payload_json,
                        reasons_json, status, created_at, decided_at, consumed_at
                 FROM approvals WHERE id = ?1",
                [id],
                row_from,
            )
            .optional()
            .map_err(|e| StorageError::Invariant(format!("approval get: {e}")))
        })
    }

    pub fn list_for_run(db: &Db, run_id: &str) -> Result<Vec<ApprovalRow>, StorageError> {
        db.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT id, run_id, session_id, action_kind, action_digest, payload_json,
                            reasons_json, status, created_at, decided_at, consumed_at
                     FROM approvals WHERE run_id = ?1 ORDER BY created_at, id",
                )
                .map_err(|e| StorageError::Invariant(format!("approval list: {e}")))?;
            let rows = stmt
                .query_map([run_id], row_from)
                .map_err(|e| StorageError::Invariant(format!("approval list: {e}")))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| StorageError::Invariant(format!("approval list: {e}")))?;
            Ok(rows)
        })
    }

    /// Grant or deny: pending → decided. Returns false when the row was
    /// not pending (already decided — a second grant cannot overwrite a
    /// denial or re-grant a consumed row).
    pub fn decide(db: &Db, id: &str, grant: bool) -> Result<bool, StorageError> {
        let now = chrono::Utc::now().to_rfc3339();
        let status = if grant { "granted" } else { "denied" };
        db.with_conn(|conn| {
            let n = conn
                .execute(
                    "UPDATE approvals SET status = ?2, decided_at = ?3
                     WHERE id = ?1 AND status = 'pending'",
                    rusqlite::params![id, status, now],
                )
                .map_err(|e| StorageError::Invariant(format!("approval decide: {e}")))?;
            Ok(n == 1)
        })
    }

    /// THE double-submit guard: `granted → consumed` in one statement,
    /// success = exactly one row changed. Two concurrent consumers of
    /// the same grant cannot both observe `consumed = true`.
    pub fn consume(db: &Db, id: &str) -> Result<ConsumeOutcome, StorageError> {
        let now = chrono::Utc::now().to_rfc3339();
        db.with_conn(|conn| {
            let n = conn
                .execute(
                    "UPDATE approvals SET status = 'consumed', consumed_at = ?2
                     WHERE id = ?1 AND status = 'granted'",
                    rusqlite::params![id, now],
                )
                .map_err(|e| StorageError::Invariant(format!("approval consume: {e}")))?;
            Ok(ConsumeOutcome { consumed: n == 1 })
        })
    }

    /// ZDR purge (PSD §3.4): hard-delete every approval row of a run
    /// (secure_delete=ON zeroes the freed pages on the next write).
    pub fn purge_for_run(db: &Db, run_id: &str) -> Result<usize, StorageError> {
        db.with_conn(|conn| {
            conn.execute("DELETE FROM approvals WHERE run_id = ?1", [run_id])
                .map_err(|e| StorageError::Invariant(format!("approval purge: {e}")))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn db() -> Db {
        Db::open_in_memory().expect("db")
    }

    fn row_json() -> String {
        json!({"amount_cents": 1999, "merchant": "ACME"}).to_string()
    }

    #[test]
    fn lifecycle_is_pending_decide_consume_once() {
        let db = db();
        ApprovalStore::create(
            &db,
            NewApproval {
                id: "ap-1",
                run_id: "run-1",
                session_id: Some("sess-1"),
                action_kind: "payment",
                action_digest: "deadbeef",
                payload_json: &row_json(),
                reasons_json: "[\"over threshold\"]",
                status: "pending",
            },
        )
        .expect("create");

        // Consume while pending is refused by the atomic guard.
        let out = ApprovalStore::consume(&db, "ap-1").expect("consume");
        assert!(!out.consumed, "pending row must not be consumable");

        // Grant, then consume exactly once.
        assert!(ApprovalStore::decide(&db, "ap-1", true).expect("grant"));
        let out = ApprovalStore::consume(&db, "ap-1").expect("consume");
        assert!(out.consumed, "first consume of a granted row wins");
        // Replay: the second consume loses.
        let out = ApprovalStore::consume(&db, "ap-1").expect("consume");
        assert!(!out.consumed, "double-submit must lose the row transition");
        assert_eq!(
            ApprovalStore::get(&db, "ap-1")
                .expect("row")
                .unwrap()
                .status,
            "consumed"
        );

        // A consumed row cannot be re-granted (decide only moves pending).
        assert!(!ApprovalStore::decide(&db, "ap-1", true).expect("regrant"));
    }

    #[test]
    fn denial_is_terminal_and_cannot_be_regranted() {
        let db = db();
        ApprovalStore::create(
            &db,
            NewApproval {
                id: "ap-2",
                run_id: "run-1",
                session_id: None,
                action_kind: "navigate",
                action_digest: "cafe01",
                payload_json: "{}",
                reasons_json: "[]",
                status: "pending",
            },
        )
        .expect("create");
        assert!(ApprovalStore::decide(&db, "ap-2", false).expect("deny"));
        // Re-grant over a denial: refused (single pending transition).
        assert!(!ApprovalStore::decide(&db, "ap-2", true).expect("regrant"));
        // And a denied row is not consumable.
        let out = ApprovalStore::consume(&db, "ap-2").expect("consume");
        assert!(!out.consumed);
    }

    #[test]
    fn purge_for_run_removes_every_row() {
        let db = db();
        for i in 0..3 {
            ApprovalStore::create(
                &db,
                NewApproval {
                    id: &format!("ap-r-{i}"),
                    run_id: "run-9",
                    session_id: None,
                    action_kind: "payment",
                    action_digest: "aa",
                    payload_json: "{}",
                    reasons_json: "[]",
                    status: "pending",
                },
            )
            .expect("create");
        }
        ApprovalStore::create(
            &db,
            NewApproval {
                id: "ap-other",
                run_id: "run-8",
                session_id: None,
                action_kind: "payment",
                action_digest: "bb",
                payload_json: "{}",
                reasons_json: "[]",
                status: "pending",
            },
        )
        .expect("create");
        let n = ApprovalStore::purge_for_run(&db, "run-9").expect("purge");
        assert_eq!(n, 3);
        assert!(ApprovalStore::get(&db, "ap-r-0").expect("get").is_none());
        assert!(ApprovalStore::get(&db, "ap-other").expect("get").is_some());
    }
}
