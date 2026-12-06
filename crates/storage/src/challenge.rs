//! Durable challenge/CAPTCHA reports (M2-08, ADR-029). The latest row
//! per session is the current state; handoff/solver routing flags are
//! stored so a decision survives restarts and is auditable in SQL.

use core_domain::LbapId;
use rusqlite::OptionalExtension;

use crate::engine::{Db, StorageError};

/// One durable detection report, mirroring `challenge_reports` 1:1.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ChallengeRow {
    pub id: LbapId,
    pub session_id: LbapId,
    /// `none` | `widget` | `bot_wall` (ADR-029 taxonomy).
    pub kind: String,
    pub signals: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page_title: Option<String>,
    pub handoff_requested: bool,
    pub solver_dispatched: bool,
    pub detected_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<String>,
}

/// Store for durable challenge reports.
pub struct ChallengeStore;

const KINDS: &[&str] = &["none", "widget", "bot_wall"];

impl ChallengeStore {
    /// Insert a new report; it becomes the session's latest by
    /// `detected_at` (monotonic via ORDER BY detected_at DESC, id DESC).
    pub fn record(
        db: &Db,
        session_id: LbapId,
        kind: &str,
        signals: &[String],
        page_url: Option<&str>,
        page_title: Option<&str>,
    ) -> Result<ChallengeRow, StorageError> {
        if !KINDS.contains(&kind) {
            return Err(StorageError::Invariant(format!(
                "invalid challenge kind: {kind}"
            )));
        }
        let id = LbapId::generate();
        let now = chrono::Utc::now().to_rfc3339();
        let signals_json =
            serde_json::to_string(signals).map_err(|e| StorageError::Invariant(e.to_string()))?;
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO challenge_reports
                     (id, session_id, kind, signals_json, page_url, page_title,
                      handoff_requested, solver_dispatched, detected_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, 0, ?7)",
                rusqlite::params![
                    id.to_string(),
                    session_id.to_string(),
                    kind,
                    signals_json,
                    page_url,
                    page_title,
                    now,
                ],
            )?;
            Ok(())
        })?;
        Self::latest(db, session_id)?
            .ok_or_else(|| StorageError::Invariant("report missing after insert".into()))
    }

    /// The session's current report (latest by detected_at, then id).
    pub fn latest(db: &Db, session_id: LbapId) -> Result<Option<ChallengeRow>, StorageError> {
        db.with_conn(|conn| {
            conn.query_row(
                "SELECT id, session_id, kind, signals_json, page_url, page_title,
                        handoff_requested, solver_dispatched, detected_at, resolved_at
                 FROM challenge_reports WHERE session_id = ?1
                 ORDER BY detected_at DESC, id DESC LIMIT 1",
                rusqlite::params![session_id.to_string()],
                Self::map_row,
            )
            .optional()
            .map_err(StorageError::from)
        })
    }

    /// Flag the latest report for human handoff.
    pub fn set_handoff(
        db: &Db,
        session_id: LbapId,
        requested: bool,
    ) -> Result<ChallengeRow, StorageError> {
        Self::update_latest(db, session_id, "handoff_requested", requested)
    }

    /// Mark the latest report as dispatched to an external solver.
    pub fn set_solver_dispatched(
        db: &Db,
        session_id: LbapId,
        dispatched: bool,
    ) -> Result<ChallengeRow, StorageError> {
        Self::update_latest(db, session_id, "solver_dispatched", dispatched)
    }

    /// The human handled it: stamp resolved_at on the latest report.
    pub fn resolve(db: &Db, session_id: LbapId) -> Result<ChallengeRow, StorageError> {
        let now = chrono::Utc::now().to_rfc3339();
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE challenge_reports SET resolved_at = ?2
                 WHERE id = (SELECT id FROM challenge_reports WHERE session_id = ?1
                             ORDER BY detected_at DESC, id DESC LIMIT 1)",
                rusqlite::params![session_id.to_string(), now],
            )?;
            Ok(())
        })?;
        Self::latest(db, session_id)?
            .ok_or_else(|| StorageError::Invariant("no report to resolve".into()))
    }

    /// ZDR purge cascade (delete + purge remove the whole session).
    pub fn delete_for_session(db: &Db, session_id: LbapId) -> Result<(), StorageError> {
        db.with_conn(|conn| {
            conn.execute(
                "DELETE FROM challenge_reports WHERE session_id = ?1",
                rusqlite::params![session_id.to_string()],
            )?;
            Ok(())
        })
    }

    fn update_latest(
        db: &Db,
        session_id: LbapId,
        column: &str,
        value: bool,
    ) -> Result<ChallengeRow, StorageError> {
        // Column names are compile-time constants below — never user input.
        let sql = match column {
            "handoff_requested" => {
                "UPDATE challenge_reports SET handoff_requested = ?2
                 WHERE id = (SELECT id FROM challenge_reports WHERE session_id = ?1
                             ORDER BY detected_at DESC, id DESC LIMIT 1)"
            }
            "solver_dispatched" => {
                "UPDATE challenge_reports SET solver_dispatched = ?2
                 WHERE id = (SELECT id FROM challenge_reports WHERE session_id = ?1
                             ORDER BY detected_at DESC, id DESC LIMIT 1)"
            }
            _ => return Err(StorageError::Invariant("unknown flag column".into())),
        };
        db.with_conn(|conn| {
            conn.execute(sql, rusqlite::params![session_id.to_string(), value])?;
            Ok(())
        })?;
        Self::latest(db, session_id)?
            .ok_or_else(|| StorageError::Invariant("no report to update".into()))
    }

    fn map_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ChallengeRow> {
        let parse_id = |idx: usize| -> rusqlite::Result<LbapId> {
            LbapId::parse(&row.get::<_, String>(idx)?).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    idx,
                    rusqlite::types::Type::Text,
                    e.to_string().into(),
                )
            })
        };
        let signals_json: String = row.get(3)?;
        Ok(ChallengeRow {
            id: parse_id(0)?,
            session_id: parse_id(1)?,
            kind: row.get(2)?,
            signals: serde_json::from_str(&signals_json).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    3,
                    rusqlite::types::Type::Text,
                    e.to_string().into(),
                )
            })?,
            page_url: row.get(4)?,
            page_title: row.get(5)?,
            handoff_requested: row.get::<_, i64>(6)? != 0,
            solver_dispatched: row.get::<_, i64>(7)? != 0,
            detected_at: row.get(8)?,
            resolved_at: row.get(9)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_latest_handoff_resolve_round_trip() {
        let db = Db::open_in_memory().expect("db");
        crate::migrations::apply(&db).expect("migrations");
        let sid = LbapId::generate();
        let first = ChallengeStore::record(
            &db,
            sid,
            "widget",
            &["grecaptcha-widget".into()],
            Some("https://x.test/"),
            Some("Sign up"),
        )
        .expect("record");
        assert_eq!(first.kind, "widget");
        assert!(!first.handoff_requested);
        // A second detection becomes the latest.
        let second =
            ChallengeStore::record(&db, sid, "bot_wall", &["wall-title".into()], None, None)
                .expect("record");
        let latest = ChallengeStore::latest(&db, sid)
            .expect("latest")
            .expect("row");
        assert_eq!(latest.id, second.id);
        assert_eq!(latest.signals, vec!["wall-title".to_string()]);
        // Handoff + resolve flow on the latest row.
        let flagged = ChallengeStore::set_handoff(&db, sid, true).expect("handoff");
        assert!(flagged.handoff_requested);
        let resolved = ChallengeStore::resolve(&db, sid).expect("resolve");
        assert!(resolved.resolved_at.is_some());
        assert!(resolved.handoff_requested, "flags survive resolve");
        // The first row is untouched history.
        let all = db
            .with_conn(|conn| {
                let mut stmt =
                    conn.prepare("SELECT COUNT(*) FROM challenge_reports WHERE session_id = ?1")?;
                stmt.query_row(rusqlite::params![sid.to_string()], |r| r.get::<_, i64>(0))
                    .map_err(StorageError::from)
            })
            .expect("count");
        assert_eq!(all, 2);
    }

    #[test]
    fn invalid_kind_and_purge_cascade_are_honest() {
        let db = Db::open_in_memory().expect("db");
        crate::migrations::apply(&db).expect("migrations");
        let sid = LbapId::generate();
        assert!(ChallengeStore::record(&db, sid, "captcha?", &[], None, None).is_err());
        ChallengeStore::record(&db, sid, "none", &[], None, None).expect("record");
        ChallengeStore::delete_for_session(&db, sid).expect("purge");
        assert!(ChallengeStore::latest(&db, sid).expect("gone").is_none());
    }
}
