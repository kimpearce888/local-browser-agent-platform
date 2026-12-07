//! Backup/restore file helpers (ADR-043 §5): the versioned
//! `IamSnapshot` serialized as pretty JSON, with the audit chain
//! RE-VERIFIED after every restore — a restored tampered chain is
//! reported, never silently trusted.

use std::path::Path;

use serde::{Deserialize, Serialize};
use storage::iam::{IamError, IamSnapshot, IamStore};
use storage::Db;

#[derive(Debug, Serialize, Deserialize)]
pub struct RestoreSummary {
    pub users: usize,
    pub teams: usize,
    pub memberships: usize,
    pub tokens: usize,
    pub audit_rows: usize,
    pub audit_chain_head: String,
}

/// Write a full IAM snapshot to `path` (pretty JSON).
pub fn backup_to_path(db: &Db, path: &Path) -> Result<u64, IamError> {
    let snapshot = IamStore::backup(db)?;
    let json = serde_json::to_string_pretty(&snapshot)
        .map_err(|e| IamError::Db(format!("snapshot json: {e}")))?;
    std::fs::write(path, json.as_bytes())
        .map_err(|e| IamError::Db(format!("write {}: {e}", path.display())))?;
    Ok(json.len() as u64)
}

/// Restore from a snapshot file into a (typically fresh) store. The
/// audit chain is verified as part of `IamStore::restore` — the
/// returned summary therefore attests to an INTACT chain.
pub fn restore_from_path(db: &Db, path: &Path) -> Result<RestoreSummary, IamError> {
    let bytes =
        std::fs::read(path).map_err(|e| IamError::Db(format!("read {}: {e}", path.display())))?;
    let snapshot: IamSnapshot =
        serde_json::from_slice(&bytes).map_err(|e| IamError::Db(format!("snapshot parse: {e}")))?;
    let report = IamStore::restore(db, &snapshot)?;
    Ok(RestoreSummary {
        users: report.users,
        teams: report.teams,
        memberships: report.memberships,
        tokens: report.tokens,
        audit_rows: report.audit_rows,
        audit_chain_head: report.audit_chain_head,
    })
}
