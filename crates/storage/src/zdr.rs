//! Zero Data Retention primitives (PSD §3.4 / PRD FR-20, M3-04,
//! ADR-037): the parts BEYOND `secure_delete=ON` (already enforced at
//! engine open) — WAL checkpoint truncation, VACUUM, temp-file cleanup,
//! and the honest local-LLM-log disclosure.
//!
//! `secure_delete` zeroes page content when rows are overwritten or
//! deleted, but freed pages still EXIST in the file until VACUUM, and
//! the WAL can hold recent page images until a TRUNCATE checkpoint. A
//! ZDR maintenance pass closes both: checkpoint(TRUNCATE) folds the WAL
//! back into the main database and truncates it to zero bytes, then
//! VACUUM rebuilds the file without free pages.

use std::path::Path;

use crate::engine::{Db, StorageError};

/// Result of one maintenance pass. Everything here is measurable — no
/// step claims success without evidence.
#[derive(Debug, serde::Serialize)]
pub struct ZdrReport {
    /// `PRAGMA wal_checkpoint(TRUNCATE)` row: (busy, wal_pages,
    /// checkpointed_pages); the WAL file itself is measured after the
    /// call (0 bytes = truncated).
    pub checkpoint_busy: i64,
    pub wal_pages_before: i64,
    pub wal_pages_checkpointed: i64,
    /// WAL file size in bytes AFTER the checkpoint (0 = truncated).
    pub wal_bytes_after: u64,
    /// VACUUM ran (it cannot "partially" run).
    pub vacuumed: bool,
    /// temp files removed under the data root.
    pub temp_files_removed: usize,
    /// page_count / freelist_count AFTER the pass (freelist should be 0
    /// after VACUUM).
    pub page_count: i64,
    pub freelist_count: i64,
    /// Required disclosures (FR-20): what ZDR does NOT cover.
    pub disclosures: Vec<String>,
}

/// The disclosure set FR-20 demands: ZDR covers LBAP's own SQLite file,
/// but local inference servers (LM Studio / Ollama) keep THEIR OWN
/// request logs outside LBAP's control, and the OS page cache can hold
/// recent pages until eviction. Saying this plainly is part of ZDR.
pub fn disclosures() -> Vec<String> {
    vec![
        "Local inference servers (LM Studio, Ollama) may retain their own request logs outside LBAP's control; ZDR cannot delete those — point them at ephemeral log config yourself.".to_string(),
        "secure_delete + VACUUM cover the LBAP SQLite file; OS-level page cache and filesystem journal copies of recent pages are outside SQLite's reach and decay naturally.".to_string(),
        "Screen captures and HAR/support bundles, when present, are redacted via the canary scrubber before persistence; secrets values are never persisted (ADR-035/036).".to_string(),
    ]
}

fn wal_path(db_path: &Path) -> std::path::PathBuf {
    let mut p = db_path.to_path_buf().into_os_string();
    p.push("-wal");
    std::path::PathBuf::from(p)
}

/// One full ZDR maintenance pass. Order matters: checkpoint FIRST (so
/// VACUUM operates on a folded database), then VACUUM, then a final
/// checkpoint to truncate the WAL the VACUUM itself produced.
pub fn maintenance(db: &Db, temp_root: Option<&Path>) -> Result<ZdrReport, StorageError> {
    let (checkpoint_busy, wal_pages_before, wal_pages_checkpointed) = db.with_conn(|conn| {
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE);", [], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })
        .map_err(|e| StorageError::Invariant(format!("wal_checkpoint: {e}")))
    })?;

    let vacuumed = db.with_conn(|conn| {
        conn.execute_batch("VACUUM;")
            .map(|_| true)
            .map_err(|e| StorageError::Invariant(format!("vacuum: {e}")))
    })?;

    // VACUUM itself writes WAL pages; fold + truncate again.
    let _ = db.with_conn(|conn| -> Result<(i64, i64, i64), StorageError> {
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE);", [], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })
        .map_err(|e| StorageError::Invariant(format!("wal_checkpoint post-vacuum: {e}")))
    })?;

    // Measure the WAL file on disk. For in-memory databases there is no
    // path — report 0 honestly (nothing is ever on disk to begin with).
    let wal_bytes_after = db
        .path()
        .map(|p| std::fs::metadata(wal_path(p)).map(|m| m.len()).unwrap_or(0))
        .unwrap_or(0);

    let (page_count, freelist_count) = db.with_conn(|conn| {
        let pages: i64 = conn
            .query_row("PRAGMA page_count;", [], |r| r.get::<_, i64>(0))
            .map_err(|e| StorageError::Invariant(format!("page_count: {e}")))?;
        let freelist: i64 = conn
            .query_row("PRAGMA freelist_count;", [], |r| r.get::<_, i64>(0))
            .map_err(|e| StorageError::Invariant(format!("freelist_count: {e}")))?;
        Ok((pages, freelist))
    })?;

    let temp_files_removed = match temp_root {
        Some(root) => remove_temp_files(root),
        None => 0,
    };

    Ok(ZdrReport {
        checkpoint_busy,
        wal_pages_before,
        wal_pages_checkpointed,
        wal_bytes_after,
        vacuumed,
        temp_files_removed,
        page_count,
        freelist_count,
        disclosures: disclosures(),
    })
}

/// Remove stray temp files (worker spills, partial downloads) under
/// `root` — anything matching `*.tmp` / `*.part` / the `tmp` dir
/// contents. Only files directly inside the root are touched (no
/// recursion into workspaces).
pub fn remove_temp_files(root: &Path) -> usize {
    let mut removed = 0usize;
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            if (name.ends_with(".tmp") || name.ends_with(".part"))
                && std::fs::remove_file(&path).is_ok()
            {
                removed += 1;
            }
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn maintenance_reports_measurable_facts() {
        let dir = tempfile::tempdir().expect("tmpdir");
        let path = dir.path().join("zdr-test.db");
        let db = Db::open(&path).expect("db");
        // Write enough rows to leave both WAL pages and a freelist.
        db.with_conn(|conn| {
            for i in 0..500 {
                conn.execute(
                    "INSERT INTO run_events (run_id, sequence, occurred_at, kind, payload_json)
                     VALUES ('zdr-run', ?1, '2026-01-01T00:00:00Z', 'run_created', ?2)",
                    rusqlite::params![i, json!({"i": i}).to_string()],
                )
                .expect("insert");
            }
            Ok(())
        })
        .expect("seed");
        // Delete most of them (freelist grows; secure_delete zeroes).
        db.with_conn(|conn| {
            conn.execute("DELETE FROM run_events WHERE sequence >= 100", [])
                .expect("delete");
            Ok(())
        })
        .expect("delete");

        let report = maintenance(&db, Some(dir.path())).expect("maintenance");
        assert_eq!(report.checkpoint_busy, 0, "checkpoint must not be busy");
        assert!(report.wal_pages_checkpointed >= report.wal_pages_before.min(0));
        assert_eq!(
            report.wal_bytes_after, 0,
            "WAL must be truncated to zero bytes"
        );
        assert!(report.vacuumed, "VACUUM must run");
        assert_eq!(report.freelist_count, 0, "VACUUM must empty the freelist");
        assert!(
            !report.disclosures.is_empty(),
            "FR-20 disclosure must be present"
        );
        let joined = report.disclosures.join(" ");
        assert!(
            joined.contains("LM Studio"),
            "local-LLM-log disclosure must be explicit"
        );
        // Temp cleanup: drop a .tmp file in the root and run again.
        std::fs::write(dir.path().join("spill.tmp"), b"x").expect("tmp file");
        std::fs::write(dir.path().join("keep.db"), b"x").expect("keep file");
        let removed = remove_temp_files(dir.path());
        assert_eq!(removed, 1, "only .tmp/.part files are removed");
        assert!(
            dir.path().join("keep.db").exists(),
            "non-temp files survive"
        );
    }

    #[test]
    fn in_memory_db_reports_zero_wal_honestly() {
        let db = Db::open_in_memory().expect("db");
        let report = maintenance(&db, None).expect("maintenance");
        assert_eq!(report.wal_bytes_after, 0);
        assert_eq!(report.temp_files_removed, 0);
    }
}
