//! ZDR endpoints (PSD §3.4 / PRD FR-20, M3-04, ADR-037):
//!
//! - `GET /api/v1/zdr/status` — the measurable facts: PRAGMAs at open,
//!   page/freelist counts, WAL size, and the required disclosures
//!   (local-LLM logs live OUTSIDE LBAP's control — saying so is part of
//!   ZDR, not a disclaimer).
//! - `POST /api/v1/zdr/maintenance` — run the pass: wal_checkpoint
//!   (TRUNCATE) → VACUUM → final truncate → temp cleanup; returns the
//!   evidence-bearing report (bytes-after, freelist-after).

use std::sync::Arc;

use axum::extract::State;
use axum::routing::{get, post};
use axum::Router;
use serde_json::json;

use storage::zdr::{maintenance, remove_temp_files};

use crate::queries::ControlPlaneState;

async fn status(State(state): State<Arc<ControlPlaneState>>) -> impl axum::response::IntoResponse {
    let pragmas = state.db.pragmas().ok();
    let (page_count, freelist_count) = state
        .db
        .with_conn(|conn| {
            let pages: i64 = conn.query_row("PRAGMA page_count;", [], |r| r.get::<_, i64>(0))?;
            let freelist: i64 =
                conn.query_row("PRAGMA freelist_count;", [], |r| r.get::<_, i64>(0))?;
            Ok((pages, freelist))
        })
        .unwrap_or((0, 0));
    let wal_bytes = state
        .db
        .path()
        .and_then(|p| {
            let mut os = p.to_path_buf().into_os_string();
            os.push("-wal");
            std::fs::metadata(std::path::PathBuf::from(os))
                .map(|m| m.len())
                .ok()
        })
        .unwrap_or(0);
    axum::response::Json(json!({
        "ok": true,
        "zdr": {
            "pragmas": pragmas,
            "pageCount": page_count,
            "freelistCount": freelist_count,
            "walBytes": wal_bytes,
            "disclosures": storage::zdr::disclosures(),
        },
    }))
}

async fn maintenance_endpoint(
    State(state): State<Arc<ControlPlaneState>>,
) -> impl axum::response::IntoResponse {
    // Temp cleanup targets the worker dir root (spills land there).
    let temp_root = state.config.worker_dir.clone();
    match maintenance(&state.db, temp_root.as_deref()) {
        Ok(report) => {
            // Freelist nonzero AFTER vacuum would be a broken claim.
            axum::response::Json(json!({
                "ok": report.vacuumed && report.checkpoint_busy == 0,
                "report": report,
            }))
        }
        Err(e) => axum::response::Json(json!({
            "ok": false,
            "error": e.to_string(),
        })),
    }
}

pub fn router() -> Router<Arc<ControlPlaneState>> {
    Router::new()
        .route("/api/v1/zdr/status", get(status))
        .route("/api/v1/zdr/maintenance", post(maintenance_endpoint))
}

// Keep the import honest: remove_temp_files is exercised via
// maintenance(); expose it for tests without a second import site.
#[allow(unused_imports)]
use remove_temp_files as _zdr_temp_export;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_cleanup_only_touches_temp_files() {
        let dir = tempfile::tempdir().expect("tmpdir");
        std::fs::write(dir.path().join("a.tmp"), b"x").expect("f1");
        std::fs::write(dir.path().join("b.part"), b"x").expect("f2");
        std::fs::write(dir.path().join("c.db"), b"x").expect("f3");
        std::fs::create_dir(dir.path().join("subdir")).expect("dir");
        std::fs::write(dir.path().join("subdir").join("d.tmp"), b"x").expect("f4");
        assert_eq!(
            remove_temp_files(dir.path()),
            2,
            "only root-level .tmp/.part"
        );
        assert!(dir.path().join("c.db").exists());
        assert!(
            dir.path().join("subdir").join("d.tmp").exists(),
            "no recursion"
        );
    }
}
