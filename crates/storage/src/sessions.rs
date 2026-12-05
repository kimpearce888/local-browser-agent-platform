//! Durable sessions (M2-01, ADR-022) — the anchor every run, workspace and
//! queue message hangs off. Status mirrors the Cloud V4 `SessionInfo.status`
//! enum exactly; the legal graph lives in `core_domain::SessionState`.

use core_domain::{LbapId, SessionState};
use rusqlite::OptionalExtension;

use crate::engine::{Db, StorageError};

/// One durable session, mirroring the `sessions` table 1:1.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SessionRow {
    pub id: LbapId,
    pub project_id: LbapId,
    pub status: SessionState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<LbapId>,
    /// The task the session was created for (v4 `SessionInfo.task`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_run_id: Option<LbapId>,
    /// Session spending cap in USD (v4 cost-cap budget scope).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_cap_usd: Option<f64>,
    /// Free-form JSON metadata (browser settings: allowResizing,
    /// pdfRendererEnabled, screen dims, timeout, extension ids…).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
    pub created_at: String,
    pub updated_at: String,
}

/// Store for durable session rows.
pub struct SessionStore;

impl SessionStore {
    /// Create a session in the `queued` state, optionally with the v4
    /// context (task, workspace binding, browser metadata) known up front.
    pub fn create_with_context(
        db: &Db,
        project_id: LbapId,
        task: Option<&str>,
        workspace_id: Option<LbapId>,
        metadata: Option<&serde_json::Value>,
    ) -> Result<SessionRow, StorageError> {
        let id = LbapId::generate();
        let now = chrono::Utc::now().to_rfc3339();
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO sessions (id, project_id, status, workspace_id, task, metadata, created_at, updated_at)
                 VALUES (?1, ?2, 'queued', ?3, ?4, ?5, ?6, ?6)",
                rusqlite::params![
                    id.to_string(),
                    project_id.to_string(),
                    workspace_id.map(|w| w.to_string()),
                    task,
                    metadata.map(|m| m.to_string()),
                    now
                ],
            )?;
            Ok(())
        })?;
        Self::get(db, id)?.ok_or(StorageError::Invariant(
            "session INSERT succeeded but the row is unreadable — corrupt index".to_string(),
        ))
    }

    /// Create a session in the `queued` state.
    pub fn create(db: &Db, project_id: LbapId) -> Result<SessionRow, StorageError> {
        Self::create_with_context(db, project_id, None, None, None)
    }

    /// Patch mutable v4 context fields. `metadata` REPLACES the JSON blob.
    pub fn update(
        db: &Db,
        session_id: LbapId,
        patch: &SessionPatch,
    ) -> Result<SessionRow, StorageError> {
        // Validate the row exists first (a no-op UPDATE on a missing id
        // would otherwise pretend success).
        Self::get(db, session_id)?
            .ok_or_else(|| StorageError::Invariant(format!("session {session_id} not found")))?;
        let now = chrono::Utc::now().to_rfc3339();
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE sessions SET
                     title = COALESCE(?2, title),
                     task = COALESCE(?3, task),
                     metadata = COALESCE(?4, metadata),
                     cost_cap_usd = CASE WHEN ?5 THEN NULL ELSE COALESCE(?6, cost_cap_usd) END,
                     updated_at = ?7
                 WHERE id = ?1",
                rusqlite::params![
                    session_id.to_string(),
                    patch.title,
                    patch.task,
                    patch.metadata.as_ref().map(|m| m.to_string()),
                    patch.clear_cost_cap,
                    patch.cost_cap_usd,
                    now
                ],
            )?;
            Ok(())
        })?;
        Ok(Self::get(db, session_id)?.expect("row just updated"))
    }

    /// Record the newest run bound to this session (v4 `latestRunId`).
    pub fn set_latest_run(db: &Db, session_id: LbapId, run_id: LbapId) -> Result<(), StorageError> {
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE sessions SET latest_run_id = ?2, updated_at = ?3 WHERE id = ?1",
                rusqlite::params![
                    session_id.to_string(),
                    run_id.to_string(),
                    chrono::Utc::now().to_rfc3339()
                ],
            )?;
            Ok(())
        })
    }

    /// Fetch one session.
    pub fn get(db: &Db, session_id: LbapId) -> Result<Option<SessionRow>, StorageError> {
        let id = session_id.to_string();
        db.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT * FROM sessions WHERE id = ?1",
                    [&id],
                    row_to_session,
                )
                .optional()?)
        })
    }

    /// List sessions newest-first, optionally scoped to one project.
    pub fn list(
        db: &Db,
        project_id: Option<LbapId>,
        limit: usize,
    ) -> Result<Vec<SessionRow>, StorageError> {
        let limit = limit.clamp(1, 500) as i64;
        db.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT * FROM sessions
                 WHERE (?1 IS NULL OR project_id = ?1)
                 ORDER BY created_at DESC, id DESC LIMIT ?2",
            )?;
            let rows = stmt
                .query_map(
                    rusqlite::params![project_id.map(|p| p.to_string()), limit],
                    row_to_session,
                )?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    /// Transition `session -> next` through the `SessionState` graph.
    pub fn transition(
        db: &Db,
        session_id: LbapId,
        next: SessionState,
    ) -> Result<SessionRow, StorageError> {
        let row = Self::get(db, session_id)?
            .ok_or_else(|| StorageError::Invariant(format!("session {session_id} not found")))?;
        let mut state = row.status;
        state
            .transition(next)
            .map_err(|e| StorageError::Invariant(e.to_string()))?;
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE sessions SET status = ?1, updated_at = ?2 WHERE id = ?3",
                rusqlite::params![
                    state.to_string(),
                    chrono::Utc::now().to_rfc3339(),
                    session_id.to_string()
                ],
            )?;
            Ok(())
        })?;
        Ok(Self::get(db, session_id)?.expect("row just updated"))
    }

    /// Bind a workspace (one-time set: rebinding to a DIFFERENT workspace
    /// is a conflict; rebinding the same one is a no-op).
    pub fn bind_workspace(
        db: &Db,
        session_id: LbapId,
        workspace_id: LbapId,
    ) -> Result<SessionRow, StorageError> {
        let row = Self::get(db, session_id)?
            .ok_or_else(|| StorageError::Invariant(format!("session {session_id} not found")))?;
        if let Some(current) = row.workspace_id {
            if current != workspace_id {
                return Err(StorageError::Invariant(format!(
                    "session {session_id} is already bound to workspace {current}"
                )));
            }
            return Ok(row);
        }
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE sessions SET workspace_id = ?1, updated_at = ?2 WHERE id = ?3",
                rusqlite::params![
                    workspace_id.to_string(),
                    chrono::Utc::now().to_rfc3339(),
                    session_id.to_string()
                ],
            )?;
            Ok(())
        })?;
        Ok(Self::get(db, session_id)?.expect("row just updated"))
    }
}

/// Patch payload for `SessionStore::update` — `None` leaves the column.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionPatch {
    pub title: Option<String>,
    pub task: Option<String>,
    pub metadata: Option<serde_json::Value>,
    pub cost_cap_usd: Option<f64>,
    pub clear_cost_cap: bool,
}

fn row_to_session(row: &rusqlite::Row<'_>) -> Result<SessionRow, rusqlite::Error> {
    let status_raw: String = row.get("status")?;
    Ok(SessionRow {
        id: LbapId::parse(&row.get::<_, String>("id")?)
            .expect("stored session ids are canonical uuids"),
        project_id: LbapId::parse(&row.get::<_, String>("project_id")?)
            .expect("stored project ids are canonical uuids"),
        status: status_raw
            .parse()
            .expect("stored session statuses are only ever written from the enum"),
        workspace_id: row
            .get::<_, Option<String>>("workspace_id")?
            .and_then(|w| LbapId::parse(&w).ok()),
        task: row.get("task")?,
        title: row.get("title")?,
        latest_run_id: row
            .get::<_, Option<String>>("latest_run_id")?
            .and_then(|w| LbapId::parse(&w).ok()),
        cost_cap_usd: row.get("cost_cap_usd")?,
        metadata: row
            .get::<_, Option<String>>("metadata")?
            .and_then(|raw| serde_json::from_str(&raw).ok()),
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Db {
        Db::open_in_memory().expect("in-memory db")
    }

    #[test]
    fn create_get_and_default_status() {
        let db = db();
        let project = LbapId::generate();
        let session = SessionStore::create(&db, project).expect("create");
        assert_eq!(session.status, SessionState::Queued);
        assert_eq!(session.workspace_id, None);
        let fetched = SessionStore::get(&db, session.id)
            .expect("get")
            .expect("row exists");
        assert_eq!(fetched, session);
    }

    #[test]
    fn walks_the_v4_status_graph() {
        let db = db();
        let session = SessionStore::create(&db, LbapId::generate()).expect("create");
        let s = SessionStore::transition(&db, session.id, SessionState::Dispatching)
            .expect("queued->dispatching");
        assert_eq!(s.status, SessionState::Dispatching);
        SessionStore::transition(&db, session.id, SessionState::Running)
            .expect("dispatching->running");
        let s = SessionStore::transition(&db, session.id, SessionState::Completed)
            .expect("running->completed");
        assert!(s.status.is_terminal());
        // Terminal absorbs nothing.
        assert!(SessionStore::transition(&db, session.id, SessionState::Running).is_err());
        // Unknown session errors.
        assert!(SessionStore::transition(&db, LbapId::generate(), SessionState::Queued).is_err());
    }

    #[test]
    fn list_orders_newest_first_and_scopes_by_project() {
        let db = db();
        let a = LbapId::generate();
        let b = LbapId::generate();
        for project in [a, b] {
            for _ in 0..3 {
                SessionStore::create(&db, project).expect("create");
            }
        }
        let all = SessionStore::list(&db, None, 100).expect("list");
        assert_eq!(all.len(), 6);
        let scoped = SessionStore::list(&db, Some(a), 100).expect("list");
        assert_eq!(scoped.len(), 3);
        assert!(scoped.iter().all(|s| s.project_id == a));
        let capped = SessionStore::list(&db, None, 2).expect("list");
        assert_eq!(capped.len(), 2);
    }

    #[test]
    fn workspace_binding_is_one_time() {
        let db = db();
        let session = SessionStore::create(&db, LbapId::generate()).expect("create");
        // FK: the bound workspace must be a real row.
        let ws = crate::workspaces::WorkspaceStore::create_default(&db, Some(session.id), None)
            .expect("workspace")
            .id;
        let bound = SessionStore::bind_workspace(&db, session.id, ws).expect("bind");
        assert_eq!(bound.workspace_id, Some(ws));
        // Same id again: no-op. Different id: conflict.
        let again = SessionStore::bind_workspace(&db, session.id, ws).expect("rebind same");
        assert_eq!(again.workspace_id, Some(ws));
        let err = SessionStore::bind_workspace(&db, session.id, LbapId::generate());
        assert!(err.is_err(), "rebinding to a different workspace must fail");
    }
}
