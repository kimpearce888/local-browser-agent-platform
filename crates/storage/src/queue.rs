//! Session message queues (M2-01, ADR-022) — the pull-only pipe between
//! humans and a running agent, delivered at safe turn boundaries.
//!
//! Contract:
//! - `append` → `pending`, ordered by an explicit `position` (append = max+1).
//!   A new `interrupt` SUPERSEDES older pending interrupts.
//! - `reorder` rewrites positions among pending messages only; a stale order
//!   (including a consumed message) is a conflict, never a silent no-op.
//! - `cancel` before claim only: pending → cancelled. Once claimed
//!   (`dispatching`) the message is committed to the agent turn.
//! - `claim_next` is the ONLY delivery path: the runner calls it at safe
//!   turn boundaries (between steps / task edges) with a mode priority
//!   (default interrupt → steer → queue → confirmed), the row moves to
//!   `dispatching`, and `consume`/`fail` finish the turn.
//! - `confirm` clears `needs_confirmation` for `confirmed`-mode messages —
//!   they stay pending until the human acknowledges them.

use core_domain::{LbapId, MessageMode, MessageStatus};
use rusqlite::OptionalExtension;

use crate::engine::{Db, StorageError};

/// One queued message, mirroring the `session_messages` table 1:1.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SessionMessageRow {
    pub id: i64,
    pub session_id: LbapId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<LbapId>,
    pub mode: MessageMode,
    pub status: MessageStatus,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attached_file_ids: Option<Vec<String>>,
    pub needs_confirmation: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub position: i64,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dispatched_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
}

/// Delivery priority for `claim_next` (checked in this order).
pub const CLAIM_PRIORITY: [MessageMode; 4] = [
    MessageMode::Interrupt,
    MessageMode::Steer,
    MessageMode::Queue,
    MessageMode::Confirmed,
];

/// Store for the per-session message queue.
pub struct QueueStore;

impl QueueStore {
    /// Append a message (status `pending`, positioned last). A new
    /// `interrupt` supersedes older PENDING interrupts.
    pub fn append(
        db: &Db,
        session_id: LbapId,
        run_id: Option<LbapId>,
        mode: MessageMode,
        text: &str,
        attached_file_ids: Option<&[String]>,
        needs_confirmation: bool,
    ) -> Result<SessionMessageRow, StorageError> {
        if text.is_empty() {
            return Err(StorageError::Invariant(
                "queued message text must not be empty".to_string(),
            ));
        }
        let now = chrono::Utc::now().to_rfc3339();
        let session = session_id.to_string();
        let run = run_id.map(|r| r.to_string());
        let files = attached_file_ids.map(|ids| serde_json::json!(ids).to_string());
        let mode_str = mode.to_string();
        let id = db.with_conn(|conn| {
            // The session must exist (FK is ON, but fail with a clear error).
            let exists: i64 = conn.query_row(
                "SELECT COUNT(*) FROM sessions WHERE id = ?1",
                [&session],
                |r| r.get(0),
            )?;
            if exists == 0 {
                return Err(StorageError::Invariant(format!(
                    "cannot queue a message for unknown session {session}"
                )));
            }
            let next_pos: i64 = conn.query_row(
                "SELECT COALESCE(MAX(position), 0) + 1 FROM session_messages",
                [],
                |r| r.get(0),
            )?;
            conn.execute(
                "INSERT INTO session_messages
                     (session_id, run_id, mode, status, text, attached_file_ids,
                      needs_confirmation, position, created_at)
                 VALUES (?1, ?2, ?3, 'pending', ?4, ?5, ?6, ?7, ?8)",
                rusqlite::params![
                    session,
                    run,
                    mode_str,
                    text,
                    files,
                    i64::from(needs_confirmation),
                    next_pos,
                    now
                ],
            )?;
            Ok(conn.last_insert_rowid())
        })?;
        if mode == MessageMode::Interrupt {
            Self::supersede_pending_of_mode(db, session_id, MessageMode::Interrupt, id)?;
        }
        Self::get(db, id)?.ok_or(StorageError::Invariant(
            "message INSERT succeeded but the row is unreadable".to_string(),
        ))
    }

    /// Fetch one message.
    pub fn get(db: &Db, message_id: i64) -> Result<Option<SessionMessageRow>, StorageError> {
        db.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT * FROM session_messages WHERE id = ?1",
                    [message_id],
                    row_to_message,
                )
                .optional()?)
        })
    }

    /// List messages for a session, ordered by position.
    pub fn list(
        db: &Db,
        session_id: LbapId,
        status: Option<MessageStatus>,
    ) -> Result<Vec<SessionMessageRow>, StorageError> {
        db.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT * FROM session_messages
                 WHERE session_id = ?1 AND (?2 IS NULL OR status = ?2)
                 ORDER BY position, id",
            )?;
            let rows = stmt
                .query_map(
                    rusqlite::params![session_id.to_string(), status.map(|s| s.to_string())],
                    row_to_message,
                )?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    /// Reorder pending messages: `order` lists message ids in the desired
    /// delivery order. Every pending message of the session MUST appear
    /// exactly once (a stale reorder is a conflict); non-pending ids are
    /// ignored. Positions renumber compactly 1..n AFTER the highest
    /// non-pending position so claimed history keeps its order.
    pub fn reorder(
        db: &Db,
        session_id: LbapId,
        order: &[i64],
    ) -> Result<Vec<SessionMessageRow>, StorageError> {
        let pending = Self::list(db, session_id, Some(MessageStatus::Pending))?;
        let pending_ids: Vec<i64> = pending.iter().map(|m| m.id).collect();
        if order.len() != pending_ids.len() {
            return Err(StorageError::Invariant(format!(
                "reorder must cover all {} pending messages, got {}",
                pending_ids.len(),
                order.len()
            )));
        }
        let mut sorted = order.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        if sorted != pending_ids {
            return Err(StorageError::Invariant(
                "reorder ids must be exactly the pending message ids".to_string(),
            ));
        }
        // Positions restart AFTER the highest non-pending position so that
        // consumed messages never interleave with the new batch.
        let floor: i64 = db.with_conn(|conn| {
            conn.query_row(
                "SELECT COALESCE(MAX(position), 0) FROM session_messages
                 WHERE session_id = ?1 AND status != 'pending'",
                rusqlite::params![session_id.to_string()],
                |r| r.get::<_, i64>(0),
            )
            .map_err(StorageError::from)
        })?;
        db.with_conn(|conn| {
            for (idx, id) in order.iter().enumerate() {
                conn.execute(
                    "UPDATE session_messages SET position = ?1 WHERE id = ?2",
                    rusqlite::params![floor + idx as i64 + 1, id],
                )?;
            }
            Ok(())
        })?;
        Self::list(db, session_id, Some(MessageStatus::Pending))
    }

    /// Cancel BEFORE claim: pending → cancelled. Claimed messages are
    /// committed; cancelling them is a conflict, not a no-op.
    /// Hard-delete every message row of a session (ZDR purge / session
    /// delete cascade). Cancel keeps the row for audit; this removes it.
    pub fn delete_all_for_session(db: &Db, session_id: LbapId) -> Result<usize, StorageError> {
        let sid = session_id.to_string();
        db.with_conn(|conn| {
            conn.execute("DELETE FROM session_messages WHERE session_id = ?1", [&sid])?;
            Ok(conn.changes() as usize)
        })
    }

    pub fn cancel(db: &Db, message_id: i64) -> Result<SessionMessageRow, StorageError> {
        Self::transition_status(db, message_id, MessageStatus::Cancelled)
    }

    /// Mark a pending message superseded (used by the interrupt rule).
    pub fn supersede(db: &Db, message_id: i64) -> Result<SessionMessageRow, StorageError> {
        Self::transition_status(db, message_id, MessageStatus::Superseded)
    }

    /// Clear the confirmation gate on a `confirmed`-mode message. The
    /// message stays pending until claimed.
    pub fn confirm(db: &Db, message_id: i64) -> Result<SessionMessageRow, StorageError> {
        let row = Self::get(db, message_id)?
            .ok_or_else(|| StorageError::Invariant(format!("message {message_id} not found")))?;
        if row.status != MessageStatus::Pending {
            return Err(StorageError::Invariant(
                "only pending messages can be confirmed".to_string(),
            ));
        }
        if !row.needs_confirmation {
            return Err(StorageError::Invariant(
                "message is not awaiting confirmation".to_string(),
            ));
        }
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE session_messages SET needs_confirmation = 0 WHERE id = ?1",
                [message_id],
            )?;
            Ok(())
        })?;
        Ok(Self::get(db, message_id)?.expect("row just updated"))
    }

    /// Claim the next deliverable message at a safe turn boundary.
    ///
    /// Modes are examined in `priority` order (default `CLAIM_PRIORITY`:
    /// interrupt → steer → queue → confirmed); within one mode the lowest
    /// position wins. Messages gated by `needs_confirmation` are skipped.
    /// The claimed row moves to `dispatching` with `dispatched_at` set.
    pub fn claim_next(
        db: &Db,
        session_id: LbapId,
        priority: Option<&[MessageMode]>,
    ) -> Result<Option<SessionMessageRow>, StorageError> {
        let priority = priority.unwrap_or(&CLAIM_PRIORITY);
        let now = chrono::Utc::now().to_rfc3339();
        for mode in priority {
            let claimed = db.with_conn(|conn| {
                let candidate: Option<i64> = conn
                    .query_row(
                        "SELECT id FROM session_messages
                         WHERE session_id = ?1 AND mode = ?2 AND status = 'pending'
                               AND needs_confirmation = 0
                         ORDER BY position, id LIMIT 1",
                        rusqlite::params![session_id.to_string(), mode.to_string()],
                        |r| r.get(0),
                    )
                    .optional()?;
                let Some(id) = candidate else {
                    return Ok(None);
                };
                conn.execute(
                    "UPDATE session_messages
                     SET status = 'dispatching', dispatched_at = ?2 WHERE id = ?1",
                    rusqlite::params![id, now],
                )?;
                Ok(Some(id))
            })?;
            if let Some(id) = claimed {
                return Self::get(db, id);
            }
        }
        Ok(None)
    }

    /// The claimed message reached the agent turn: dispatching → consumed.
    pub fn consume(db: &Db, message_id: i64) -> Result<SessionMessageRow, StorageError> {
        Self::finish(db, message_id, MessageStatus::Consumed)
    }

    /// Delivery failed inside the boundary: dispatching → failed.
    pub fn fail(db: &Db, message_id: i64) -> Result<SessionMessageRow, StorageError> {
        Self::finish(db, message_id, MessageStatus::Failed)
    }

    fn finish(
        db: &Db,
        message_id: i64,
        target: MessageStatus,
    ) -> Result<SessionMessageRow, StorageError> {
        Self::transition_status_with_time(db, message_id, target, true)
    }

    fn transition_status(
        db: &Db,
        message_id: i64,
        target: MessageStatus,
    ) -> Result<SessionMessageRow, StorageError> {
        Self::transition_status_with_time(db, message_id, target, false)
    }

    fn transition_status_with_time(
        db: &Db,
        message_id: i64,
        target: MessageStatus,
        stamp_finish: bool,
    ) -> Result<SessionMessageRow, StorageError> {
        let row = Self::get(db, message_id)?
            .ok_or_else(|| StorageError::Invariant(format!("message {message_id} not found")))?;
        if !row.status.can_transition_to(target) {
            return Err(StorageError::Invariant(format!(
                "illegal message transition: {} -> {target}",
                row.status
            )));
        }
        let now = chrono::Utc::now().to_rfc3339();
        db.with_conn(|conn| {
            if stamp_finish {
                conn.execute(
                    "UPDATE session_messages SET status = ?1, finished_at = ?2 WHERE id = ?3",
                    rusqlite::params![target.to_string(), now, message_id],
                )?;
            } else {
                conn.execute(
                    "UPDATE session_messages SET status = ?1 WHERE id = ?2",
                    rusqlite::params![target.to_string(), message_id],
                )?;
            }
            Ok(())
        })?;
        Ok(Self::get(db, message_id)?.expect("row just updated"))
    }

    fn supersede_pending_of_mode(
        db: &Db,
        session_id: LbapId,
        mode: MessageMode,
        keep_id: i64,
    ) -> Result<(), StorageError> {
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE session_messages SET status = 'superseded'
                 WHERE session_id = ?1 AND mode = ?2 AND status = 'pending' AND id != ?3",
                rusqlite::params![session_id.to_string(), mode.to_string(), keep_id],
            )?;
            Ok(())
        })
    }
}

fn row_to_message(row: &rusqlite::Row<'_>) -> Result<SessionMessageRow, rusqlite::Error> {
    let mode_raw: String = row.get("mode")?;
    let status_raw: String = row.get("status")?;
    let files_raw: Option<String> = row.get("attached_file_ids")?;
    Ok(SessionMessageRow {
        id: row.get("id")?,
        session_id: LbapId::parse(&row.get::<_, String>("session_id")?)
            .expect("stored session ids are canonical uuids"),
        run_id: row
            .get::<_, Option<String>>("run_id")?
            .and_then(|s| LbapId::parse(&s).ok()),
        mode: mode_raw
            .parse()
            .expect("stored message modes are only ever written from the enum"),
        status: status_raw
            .parse()
            .expect("stored message statuses are only ever written from the enum"),
        text: row.get("text")?,
        attached_file_ids: files_raw.and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok()),
        needs_confirmation: row.get::<_, i64>("needs_confirmation")? != 0,
        reason: row.get("reason")?,
        position: row.get("position")?,
        created_at: row.get("created_at")?,
        dispatched_at: row.get("dispatched_at")?,
        finished_at: row.get("finished_at")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Db {
        Db::open_in_memory().expect("in-memory db")
    }

    fn session(db: &Db) -> LbapId {
        let id = LbapId::generate();
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO sessions (id, project_id, status, created_at, updated_at)
                 VALUES (?1, 'p', 'running', 't', 't')",
                rusqlite::params![id.to_string()],
            )?;
            Ok(())
        })
        .expect("seed session");
        id
    }

    #[test]
    fn append_positions_and_files_roundtrip() {
        let db = db();
        let session = session(&db);
        let a = QueueStore::append(
            &db,
            session,
            None,
            MessageMode::Queue,
            "first",
            Some(&["f1".into()]),
            false,
        )
        .expect("append");
        let b = QueueStore::append(
            &db,
            session,
            None,
            MessageMode::Steer,
            "second",
            None,
            false,
        )
        .expect("append");
        assert_eq!((a.position, b.position), (1, 2));
        assert_eq!(
            a.attached_file_ids.as_deref(),
            Some(&["f1".to_string()][..])
        );
        assert_eq!(a.status, MessageStatus::Pending);
        assert!(
            QueueStore::append(&db, session, None, MessageMode::Queue, "", None, false).is_err()
        );
        assert!(QueueStore::append(
            &db,
            LbapId::generate(),
            None,
            MessageMode::Queue,
            "x",
            None,
            false
        )
        .is_err());
    }

    #[test]
    fn interrupt_supersedes_older_pending_interrupts() {
        let db = db();
        let session = session(&db);
        let old = QueueStore::append(
            &db,
            session,
            None,
            MessageMode::Interrupt,
            "old",
            None,
            false,
        )
        .expect("append");
        let new = QueueStore::append(
            &db,
            session,
            None,
            MessageMode::Interrupt,
            "new",
            None,
            false,
        )
        .expect("append");
        assert_eq!(
            QueueStore::get(&db, old.id).expect("get").unwrap().status,
            MessageStatus::Superseded
        );
        assert_eq!(
            QueueStore::get(&db, new.id).expect("get").unwrap().status,
            MessageStatus::Pending
        );
        // Queue-mode messages are NOT touched by the interrupt rule.
        let q = QueueStore::append(&db, session, None, MessageMode::Queue, "task", None, false)
            .expect("append");
        assert_eq!(
            QueueStore::get(&db, q.id).expect("get").unwrap().status,
            MessageStatus::Pending
        );
    }

    #[test]
    fn reorder_is_exact_permutation_of_pending_only() {
        let db = db();
        let session = session(&db);
        let a = QueueStore::append(&db, session, None, MessageMode::Queue, "a", None, false)
            .expect("a");
        let b = QueueStore::append(&db, session, None, MessageMode::Queue, "b", None, false)
            .expect("b");
        let c = QueueStore::append(&db, session, None, MessageMode::Queue, "c", None, false)
            .expect("c");
        // Missing id / duplicate / foreign id are all conflicts.
        assert!(QueueStore::reorder(&db, session, &[a.id, b.id]).is_err());
        assert!(QueueStore::reorder(&db, session, &[a.id, a.id, b.id, c.id]).is_err());
        assert!(QueueStore::reorder(&db, session, &[a.id, b.id, c.id + 999]).is_err());

        let reordered = QueueStore::reorder(&db, session, &[c.id, a.id, b.id]).expect("reorder");
        let by_id: std::collections::HashMap<i64, i64> =
            reordered.iter().map(|m| (m.id, m.position)).collect();
        assert!(by_id[&c.id] < by_id[&a.id] && by_id[&a.id] < by_id[&b.id]);

        // A consumed message can never be dragged back into the order.
        let claimed = QueueStore::claim_next(&db, session, None)
            .expect("claim")
            .unwrap();
        QueueStore::consume(&db, claimed.id).expect("consume");
        assert!(QueueStore::reorder(&db, session, &[claimed.id]).is_err());
    }

    #[test]
    fn cancel_before_claim_only() {
        let db = db();
        let session = session(&db);
        let a = QueueStore::append(&db, session, None, MessageMode::Queue, "a", None, false)
            .expect("a");
        let cancelled = QueueStore::cancel(&db, a.id).expect("cancel pending");
        assert_eq!(cancelled.status, MessageStatus::Cancelled);
        // Cancelled is terminal.
        assert!(QueueStore::cancel(&db, a.id).is_err());
        // A claimed message is committed — cancel must fail.
        let b = QueueStore::append(&db, session, None, MessageMode::Queue, "b", None, false)
            .expect("b");
        QueueStore::claim_next(&db, session, None).expect("claim b");
        assert!(QueueStore::cancel(&db, b.id).is_err());
    }

    #[test]
    fn claim_follows_priority_then_position() {
        let db = db();
        let session = session(&db);
        let q1 = QueueStore::append(&db, session, None, MessageMode::Queue, "q1", None, false)
            .expect("q1");
        let q2 = QueueStore::append(&db, session, None, MessageMode::Queue, "q2", None, false)
            .expect("q2");
        let st = QueueStore::append(&db, session, None, MessageMode::Steer, "steer", None, false)
            .expect("steer");
        let it = QueueStore::append(
            &db,
            session,
            None,
            MessageMode::Interrupt,
            "stop",
            None,
            false,
        )
        .expect("interrupt");

        let first = QueueStore::claim_next(&db, session, None)
            .expect("claim")
            .unwrap();
        assert_eq!(first.id, it.id, "interrupt outranks everything");
        QueueStore::consume(&db, first.id).expect("consume");

        let second = QueueStore::claim_next(&db, session, None)
            .expect("claim")
            .unwrap();
        assert_eq!(second.id, st.id, "steer outranks queue");
        QueueStore::consume(&db, second.id).expect("consume");

        let third = QueueStore::claim_next(&db, session, None)
            .expect("claim")
            .unwrap();
        assert_eq!(third.id, q1.id, "position order inside one mode");
        QueueStore::consume(&db, third.id).expect("consume");
        let fourth = QueueStore::claim_next(&db, session, None)
            .expect("claim")
            .unwrap();
        assert_eq!(fourth.id, q2.id);
        QueueStore::consume(&db, fourth.id).expect("consume");

        assert!(QueueStore::claim_next(&db, session, None)
            .expect("empty")
            .is_none());
    }

    #[test]
    fn confirmation_gate_blocks_claim_until_cleared() {
        let db = db();
        let session = session(&db);
        let gated = QueueStore::append(
            &db,
            session,
            None,
            MessageMode::Confirmed,
            "delete prod?",
            None,
            true,
        )
        .expect("append gated");
        assert!(gated.needs_confirmation);
        assert!(QueueStore::claim_next(&db, session, None)
            .expect("skip gated")
            .is_none());
        let confirmed = QueueStore::confirm(&db, gated.id).expect("confirm");
        assert!(!confirmed.needs_confirmation);
        let claimed = QueueStore::claim_next(&db, session, None)
            .expect("claim")
            .unwrap();
        assert_eq!(claimed.id, gated.id);
        // Dispatching → consumed records the finish stamp.
        let done = QueueStore::consume(&db, claimed.id).expect("consume");
        assert_eq!(done.status, MessageStatus::Consumed);
        assert!(done.finished_at.is_some());
    }

    #[test]
    fn consume_requires_dispatching_and_fail_records_reason_free_status() {
        let db = db();
        let session = session(&db);
        let m = QueueStore::append(&db, session, None, MessageMode::Queue, "m", None, false)
            .expect("m");
        // pending → consumed is illegal (must go through claim).
        assert!(QueueStore::consume(&db, m.id).is_err());
        QueueStore::claim_next(&db, session, None).expect("claim");
        let failed = QueueStore::fail(&db, m.id).expect("fail");
        assert_eq!(failed.status, MessageStatus::Failed);
        assert!(failed.finished_at.is_some());
    }
}
