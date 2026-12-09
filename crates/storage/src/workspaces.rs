//! Workspaces (M2-01, ADR-022) — per-session file staging areas with
//! provenance and quotas.
//!
//! The durable registry records METADATA (path, size, content type, sha256,
//! provenance); the physical bytes live under the workspace's staged
//! directory (provisioned by the API layer, wired in M2-02). Every file
//! carries `FileProvenance` (upload / staging / download) so provenance
//! questions ("where did this file come from?") are answered from the row,
//! never reconstructed. Quotas are enforced at write time
//! (`StorageError::QuotaExceeded`).

use core_domain::{FileProvenance, LbapId};
use rusqlite::OptionalExtension;

use crate::engine::{Db, StorageError};

/// Default per-workspace quota: 1 GiB.
pub const DEFAULT_WORKSPACE_MAX_BYTES: i64 = 1_073_741_824;

/// One workspace, mirroring the `workspaces` table 1:1.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct WorkspaceRow {
    pub id: LbapId,
    /// `None` allows pre-run staging before the session exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<LbapId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub archived: bool,
    pub max_bytes: i64,
    pub created_at: String,
    pub updated_at: String,
}

/// One workspace file, mirroring the `workspace_files` table 1:1.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct WorkspaceFileRow {
    pub id: LbapId,
    pub workspace_id: LbapId,
    /// Slash-separated relative path inside the workspace.
    pub path: String,
    pub size: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    pub provenance: FileProvenance,
    pub created_at: String,
}

/// Workspace usage totals (Cloud V4 `WorkspaceSizeInfo`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkspaceSize {
    pub used_bytes: i64,
    pub max_bytes: i64,
}

/// Store for workspaces and their file registries.
pub struct WorkspaceStore;

impl WorkspaceStore {
    /// Create a workspace with an explicit quota.
    pub fn create(
        db: &Db,
        session_id: Option<LbapId>,
        name: Option<&str>,
        max_bytes: i64,
    ) -> Result<WorkspaceRow, StorageError> {
        if max_bytes <= 0 {
            return Err(StorageError::Invariant(format!(
                "workspace max_bytes must be positive, got {max_bytes}"
            )));
        }
        let id = LbapId::generate();
        let now = chrono::Utc::now().to_rfc3339();
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO workspaces (id, session_id, name, archived, max_bytes, created_at, updated_at)
                 VALUES (?1, ?2, ?3, 0, ?4, ?5, ?5)",
                rusqlite::params![
                    id.to_string(),
                    session_id.map(|s| s.to_string()),
                    name,
                    max_bytes,
                    now
                ],
            )?;
            Ok(())
        })?;
        Self::get(db, id)?.ok_or(StorageError::Invariant(
            "workspace INSERT succeeded but the row is unreadable — corrupt index".to_string(),
        ))
    }

    /// Create a workspace with the default quota.
    pub fn create_default(
        db: &Db,
        session_id: Option<LbapId>,
        name: Option<&str>,
    ) -> Result<WorkspaceRow, StorageError> {
        Self::create(db, session_id, name, DEFAULT_WORKSPACE_MAX_BYTES)
    }

    /// Fetch one workspace.
    pub fn get(db: &Db, workspace_id: LbapId) -> Result<Option<WorkspaceRow>, StorageError> {
        let id = workspace_id.to_string();
        db.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT * FROM workspaces WHERE id = ?1",
                    [&id],
                    row_to_workspace,
                )
                .optional()?)
        })
    }

    /// M9-02: every workspace in creation order — the control-plane
    /// list surface (GET /api/v4/workspaces).
    pub fn list(db: &Db) -> Result<Vec<WorkspaceRow>, StorageError> {
        db.with_conn(|conn| {
            let mut stmt = conn.prepare("SELECT * FROM workspaces ORDER BY created_at, id")?;
            let rows = stmt
                .query_map([], row_to_workspace)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    /// Rename and/or archive/unarchive.
    pub fn update(
        db: &Db,
        workspace_id: LbapId,
        name: Option<Option<&str>>,
        archived: Option<bool>,
    ) -> Result<WorkspaceRow, StorageError> {
        let row = Self::get(db, workspace_id)?.ok_or_else(|| {
            StorageError::Invariant(format!("workspace {workspace_id} not found"))
        })?;
        let now = chrono::Utc::now().to_rfc3339();
        let new_name = match name {
            Some(explicit) => explicit.map(str::to_string),
            None => row.name.clone(),
        };
        let new_archived = archived.unwrap_or(row.archived);
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE workspaces SET name = ?1, archived = ?2, updated_at = ?3 WHERE id = ?4",
                rusqlite::params![
                    new_name,
                    i64::from(new_archived),
                    now,
                    workspace_id.to_string()
                ],
            )?;
            Ok(())
        })?;
        Ok(Self::get(db, workspace_id)?.expect("row just updated"))
    }

    /// Delete a workspace; its file rows cascade (the physical directory is
    /// the API layer's responsibility).
    pub fn delete(db: &Db, workspace_id: LbapId) -> Result<bool, StorageError> {
        let id = workspace_id.to_string();
        let deleted = db.with_conn(|conn| {
            conn.execute("DELETE FROM workspaces WHERE id = ?1", [&id])?;
            Ok(conn.changes() == 1)
        })?;
        Ok(deleted)
    }

    /// Register a file (quota-checked). When a file already exists at the
    /// same path, the row is REPLACED (re-upload semantics) and the quota
    /// math accounts for the freed bytes.
    #[allow(clippy::too_many_arguments)]
    pub fn add_file(
        db: &Db,
        workspace_id: LbapId,
        path: &str,
        size: i64,
        content_type: Option<&str>,
        sha256: Option<&str>,
        provenance: FileProvenance,
    ) -> Result<WorkspaceFileRow, StorageError> {
        if path.is_empty() || path.starts_with('/') || path.split('/').any(|c| c == "..") {
            return Err(StorageError::Invariant(format!(
                "workspace path must be a safe relative path, got {path:?}"
            )));
        }
        if size < 0 {
            return Err(StorageError::Invariant(
                "file size must be non-negative".to_string(),
            ));
        }
        let row = Self::get(db, workspace_id)?.ok_or_else(|| {
            StorageError::Invariant(format!("workspace {workspace_id} not found"))
        })?;
        if row.archived {
            return Err(StorageError::Invariant(format!(
                "workspace {workspace_id} is archived — writes are refused"
            )));
        }
        // Quota: used + incoming - replaced <= max. The check and the write
        // run in one connection closure so a concurrent add cannot interleave.
        let file_id = LbapId::generate();
        let now = chrono::Utc::now().to_rfc3339();
        let path_owned = path.to_string();
        let content = content_type.map(str::to_string);
        let hash = sha256.map(str::to_string);
        let prov = provenance.to_string();
        db.with_conn(|conn| {
            let replaced: i64 = conn
                .query_row(
                    "SELECT COALESCE(SUM(size), 0) FROM workspace_files
                     WHERE workspace_id = ?1 AND path = ?2",
                    rusqlite::params![workspace_id.to_string(), path_owned],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            let used: i64 = conn.query_row(
                "SELECT COALESCE(SUM(size), 0) FROM workspace_files WHERE workspace_id = ?1",
                rusqlite::params![workspace_id.to_string()],
                |r| r.get(0),
            )?;
            let projected = used - replaced + size;
            if projected > row.max_bytes {
                return Err(StorageError::QuotaExceeded {
                    used_bytes: used,
                    max_bytes: row.max_bytes,
                    requested_bytes: projected,
                });
            }
            conn.execute(
                "INSERT INTO workspace_files
                     (id, workspace_id, path, size, content_type, sha256, provenance, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(workspace_id, path) DO UPDATE SET
                     id = excluded.id, size = excluded.size,
                     content_type = excluded.content_type, sha256 = excluded.sha256,
                     provenance = excluded.provenance, created_at = excluded.created_at",
                rusqlite::params![
                    file_id.to_string(),
                    workspace_id.to_string(),
                    path_owned,
                    size,
                    content,
                    hash,
                    prov,
                    now
                ],
            )?;
            Ok(())
        })?;
        Self::get_file(db, workspace_id, path)?
            .ok_or_else(|| StorageError::Invariant("file row missing after upsert".to_string()))
    }

    /// Fetch one file by path.
    /// Register a presigned-upload row (Cloud V4 `WorkspaceFileUploadResponseItem`):
    /// the id exists immediately so it can be attached to a run, the bytes
    /// land when the PUT to the presigned URL completes (`finalize_upload`).
    /// Size is the DECLARED size until then — the listing shows a not-yet-
    /// filled row, which is the honest local analog of a pending S3 object.
    pub fn create_presigned(
        db: &Db,
        workspace_id: LbapId,
        stored_name: &str,
        content_type: Option<&str>,
        declared_size: i64,
    ) -> Result<WorkspaceFileRow, StorageError> {
        if stored_name.is_empty() || stored_name.starts_with('/') || stored_name.contains("..") {
            return Err(StorageError::Invariant(format!(
                "stored_name {stored_name:?} must be a safe relative path"
            )));
        }
        if declared_size < 0 {
            return Err(StorageError::Invariant(
                "declared upload size must be non-negative".to_string(),
            ));
        }
        let now = chrono::Utc::now().to_rfc3339();
        // Re-presigning an existing path updates the pending row in place
        // (same stored object identity, refreshed declared size).
        if let Some(existing) = Self::get_file(db, workspace_id, stored_name)? {
            db.with_conn(|conn| {
                conn.execute(
                    "UPDATE workspace_files SET size = ?2, content_type = ?3, sha256 = NULL
                     WHERE workspace_id = ?4 AND path = ?5",
                    rusqlite::params![
                        existing.id.to_string(),
                        declared_size,
                        content_type,
                        workspace_id.to_string(),
                        stored_name
                    ],
                )?;
                Ok(())
            })?;
            return Ok(Self::get_file(db, workspace_id, stored_name)?.expect("row just updated"));
        }
        let id = LbapId::generate();
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO workspace_files
                     (id, workspace_id, path, size, content_type, sha256, provenance, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, NULL, 'upload', ?6)",
                rusqlite::params![
                    id.to_string(),
                    workspace_id.to_string(),
                    stored_name,
                    declared_size,
                    content_type,
                    now
                ],
            )?;
            Ok(())
        })?;
        Ok(Self::get_file(db, workspace_id, stored_name)?.expect("row just inserted"))
    }

    /// Complete a presigned upload: replace the declared size with the real
    /// byte count and pin the SHA-256 of what actually landed.
    pub fn finalize_upload(
        db: &Db,
        workspace_id: LbapId,
        file_id: LbapId,
        actual_size: i64,
        sha256: &str,
    ) -> Result<WorkspaceFileRow, StorageError> {
        if sha256.len() != 64 || !sha256.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(StorageError::Invariant(
                "upload sha256 must be a 64-char hex digest".to_string(),
            ));
        }
        db.with_conn(|conn| {
            let affected = conn.execute(
                "UPDATE workspace_files SET size = ?2, sha256 = ?3
                 WHERE id = ?1 AND workspace_id = ?4",
                rusqlite::params![
                    file_id.to_string(),
                    actual_size,
                    sha256.to_ascii_lowercase(),
                    workspace_id.to_string()
                ],
            )?;
            if affected == 0 {
                return Err(StorageError::Invariant(format!(
                    "presigned file {file_id} not found in workspace {workspace_id}"
                )));
            }
            Ok(())
        })?;
        Ok(Self::get_file_by_id(db, workspace_id, file_id)?.expect("row just updated"))
    }

    /// Fetch a workspace file row by id (attachment resolution for
    /// `RunCreateRequest.attachedFileIds`).
    pub fn get_file_by_id(
        db: &Db,
        workspace_id: LbapId,
        file_id: LbapId,
    ) -> Result<Option<WorkspaceFileRow>, StorageError> {
        let wid = workspace_id.to_string();
        let fid = file_id.to_string();
        db.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT * FROM workspace_files WHERE workspace_id = ?1 AND id = ?2",
                    [&wid, &fid],
                    row_to_file,
                )
                .optional()?)
        })
    }

    pub fn get_file(
        db: &Db,
        workspace_id: LbapId,
        path: &str,
    ) -> Result<Option<WorkspaceFileRow>, StorageError> {
        db.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT * FROM workspace_files WHERE workspace_id = ?1 AND path = ?2",
                    rusqlite::params![workspace_id.to_string(), path],
                    row_to_file,
                )
                .optional()?)
        })
    }

    /// List files, sorted by path.
    pub fn list_files(
        db: &Db,
        workspace_id: LbapId,
    ) -> Result<Vec<WorkspaceFileRow>, StorageError> {
        db.with_conn(|conn| {
            let mut stmt = conn
                .prepare("SELECT * FROM workspace_files WHERE workspace_id = ?1 ORDER BY path")?;
            let rows = stmt
                .query_map([workspace_id.to_string()], row_to_file)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    /// Delete a file registration; returns true when a row was removed.
    pub fn remove_file(db: &Db, workspace_id: LbapId, path: &str) -> Result<bool, StorageError> {
        db.with_conn(|conn| {
            conn.execute(
                "DELETE FROM workspace_files WHERE workspace_id = ?1 AND path = ?2",
                rusqlite::params![workspace_id.to_string(), path],
            )?;
            Ok(conn.changes() == 1)
        })
    }

    /// Used/max bytes for the workspace (Cloud V4 `WorkspaceSizeInfo`).
    pub fn size(db: &Db, workspace_id: LbapId) -> Result<WorkspaceSize, StorageError> {
        let row = Self::get(db, workspace_id)?.ok_or_else(|| {
            StorageError::Invariant(format!("workspace {workspace_id} not found"))
        })?;
        let used = db.with_conn(|conn| {
            conn.query_row(
                "SELECT COALESCE(SUM(size), 0) FROM workspace_files WHERE workspace_id = ?1",
                rusqlite::params![workspace_id.to_string()],
                |r| r.get::<_, i64>(0),
            )
            .map_err(StorageError::from)
        })?;
        Ok(WorkspaceSize {
            used_bytes: used,
            max_bytes: row.max_bytes,
        })
    }
}

fn row_to_workspace(row: &rusqlite::Row<'_>) -> Result<WorkspaceRow, rusqlite::Error> {
    Ok(WorkspaceRow {
        id: parse_id(row, "id", 0)?,
        session_id: row
            .get::<_, Option<String>>("session_id")?
            .and_then(|s| LbapId::parse(&s).ok()),
        name: row.get("name")?,
        archived: row.get::<_, i64>("archived")? != 0,
        max_bytes: row.get("max_bytes")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn row_to_file(row: &rusqlite::Row<'_>) -> Result<WorkspaceFileRow, rusqlite::Error> {
    let prov_raw: String = row.get("provenance")?;
    Ok(WorkspaceFileRow {
        id: parse_id(row, "id", 0)?,
        workspace_id: parse_id(row, "workspace_id", 1)?,
        path: row.get("path")?,
        size: row.get("size")?,
        content_type: row.get("content_type")?,
        sha256: row.get("sha256")?,
        provenance: prov_raw
            .parse()
            .expect("stored provenance values are only ever written from the enum"),
        created_at: row.get("created_at")?,
    })
}

fn parse_id(row: &rusqlite::Row<'_>, col: &str, _idx: usize) -> Result<LbapId, rusqlite::Error> {
    Ok(LbapId::parse(&row.get::<_, String>(col)?)
        .expect("stored workspace ids are canonical uuids"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Db {
        Db::open_in_memory().expect("in-memory db")
    }

    #[test]
    fn list_returns_every_workspace_including_archived() {
        let db = db();
        assert!(WorkspaceStore::list(&db).expect("list").is_empty());
        let a = WorkspaceStore::create_default(&db, None, Some("first")).expect("create");
        let b = WorkspaceStore::create_default(&db, None, Some("second")).expect("create");
        WorkspaceStore::update(&db, b.id, None, Some(true)).expect("archive");
        let rows = WorkspaceStore::list(&db).expect("list");
        assert_eq!(rows.len(), 2, "archived rows stay discoverable");
        assert_eq!(rows[0].id, a.id);
        assert_eq!(rows[1].name.as_deref(), Some("second"));
        assert!(rows[1].archived);
        assert!(!rows[0].archived);
    }

    #[test]
    fn create_get_update_archive_delete_roundtrip() {
        let db = db();
        let session = LbapId::generate();
        let ws = WorkspaceStore::create_default(&db, Some(session), Some("run-1")).expect("create");
        assert_eq!(ws.max_bytes, DEFAULT_WORKSPACE_MAX_BYTES);
        assert_eq!(ws.session_id, Some(session));
        assert!(!ws.archived);

        let renamed =
            WorkspaceStore::update(&db, ws.id, Some(Some("renamed")), None).expect("rename");
        assert_eq!(renamed.name.as_deref(), Some("renamed"));
        let archived = WorkspaceStore::update(&db, ws.id, None, Some(true)).expect("archive");
        assert!(archived.archived);

        assert!(WorkspaceStore::delete(&db, ws.id).expect("delete"));
        assert!(WorkspaceStore::get(&db, ws.id).expect("get").is_none());
    }

    #[test]
    fn files_carry_provenance_and_replacements_recompute_size() {
        let db = db();
        let ws = WorkspaceStore::create_default(&db, None, None).expect("create");
        WorkspaceStore::add_file(
            &db,
            ws.id,
            "docs/readme.md",
            100,
            Some("text/markdown"),
            None,
            FileProvenance::Staging,
        )
        .expect("stage file");
        WorkspaceStore::add_file(
            &db,
            ws.id,
            "input.csv",
            250,
            Some("text/csv"),
            Some("deadbeef"),
            FileProvenance::Upload,
        )
        .expect("upload");

        let files = WorkspaceStore::list_files(&db, ws.id).expect("list");
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].provenance, FileProvenance::Staging);
        assert_eq!(files[1].provenance, FileProvenance::Upload);
        assert_eq!(files[1].sha256.as_deref(), Some("deadbeef"));

        // Re-upload at the same path replaces and keeps the quota honest.
        WorkspaceStore::add_file(
            &db,
            ws.id,
            "input.csv",
            400,
            None,
            None,
            FileProvenance::Upload,
        )
        .expect("re-upload");
        let size = WorkspaceStore::size(&db, ws.id).expect("size");
        assert_eq!(size.used_bytes, 500, "replaced row must not double-count");
        assert_eq!(files.len(), 2);

        assert!(WorkspaceStore::remove_file(&db, ws.id, "docs/readme.md").expect("remove"));
        let size = WorkspaceStore::size(&db, ws.id).expect("size");
        assert_eq!(size.used_bytes, 400);
    }

    #[test]
    fn quota_is_enforced_with_replacement_awareness() {
        let db = db();
        let ws = WorkspaceStore::create(&db, None, None, 1000).expect("create");
        WorkspaceStore::add_file(&db, ws.id, "a.bin", 600, None, None, FileProvenance::Upload)
            .expect("first file fits");
        // 600 + 500 > 1000 → quota exceeded with full accounting.
        let err =
            WorkspaceStore::add_file(&db, ws.id, "b.bin", 500, None, None, FileProvenance::Upload)
                .expect_err("over quota");
        match err {
            StorageError::QuotaExceeded {
                used_bytes,
                max_bytes,
                requested_bytes,
            } => {
                assert_eq!((used_bytes, max_bytes, requested_bytes), (600, 1000, 1100));
            }
            other => panic!("expected QuotaExceeded, got {other:?}"),
        }
        // Replacing the SAME path re-frees its bytes: 600 - 600 + 900 <= 1000.
        WorkspaceStore::add_file(&db, ws.id, "a.bin", 900, None, None, FileProvenance::Upload)
            .expect("replacement respects freed bytes");
    }

    #[test]
    fn unsafe_paths_and_archived_writes_are_refused() {
        let db = db();
        let ws = WorkspaceStore::create_default(&db, None, None).expect("create");
        assert!(
            WorkspaceStore::add_file(&db, ws.id, "", 1, None, None, FileProvenance::Upload)
                .is_err()
        );
        assert!(WorkspaceStore::add_file(
            &db,
            ws.id,
            "/abs",
            1,
            None,
            None,
            FileProvenance::Upload
        )
        .is_err());
        assert!(WorkspaceStore::add_file(
            &db,
            ws.id,
            "a/../b",
            1,
            None,
            None,
            FileProvenance::Upload
        )
        .is_err());
        assert!(
            WorkspaceStore::add_file(&db, ws.id, "x", -1, None, None, FileProvenance::Upload)
                .is_err()
        );

        WorkspaceStore::update(&db, ws.id, None, Some(true)).expect("archive");
        let err = WorkspaceStore::add_file(&db, ws.id, "y", 1, None, None, FileProvenance::Upload)
            .expect_err("archived refuses writes");
        assert!(err.to_string().contains("archived"));
    }

    #[test]
    fn workspace_delete_cascades_file_rows() {
        let db = db();
        let ws = WorkspaceStore::create_default(&db, None, None).expect("create");
        WorkspaceStore::add_file(&db, ws.id, "f", 1, None, None, FileProvenance::Download)
            .expect("file");
        WorkspaceStore::delete(&db, ws.id).expect("delete");
        assert!(WorkspaceStore::list_files(&db, ws.id)
            .expect("list")
            .is_empty());
    }
}
