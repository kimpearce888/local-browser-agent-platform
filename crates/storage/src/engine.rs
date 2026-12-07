//! SQLite engine bootstrap with the PRAGMAs LBAP depends on:
//! `journal_mode=WAL`, `synchronous=FULL`, `foreign_keys=ON`, and
//! `secure_delete=ON` (ZDR, PSD §3.4).

use std::path::Path;
use std::sync::Mutex;

use rusqlite::Connection;

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("migration error: {0}")]
    Migration(String),

    #[error("storage invariant violated: {0}")]
    Invariant(String),

    /// A workspace write would exceed its quota (M2-01, ADR-022).
    #[error("workspace quota exceeded: used={used_bytes} + requested={requested_bytes} > max={max_bytes}")]
    QuotaExceeded {
        used_bytes: i64,
        max_bytes: i64,
        requested_bytes: i64,
    },
}

/// A single-process SQLite handle. The connection is wrapped in a `Mutex`
/// because the event log performs read-modify-write transactions that must
/// serialize; blocking callers are wrapped by `spawn_blocking` upstream.
pub struct Db {
    conn: Mutex<Connection>,
    /// The database file path, when the database is a file (in-memory
    /// databases report `None` — ZDR's WAL measurement uses this).
    path: Option<std::path::PathBuf>,
}

impl Db {
    /// Open (creating if needed) the database file with LBAP's mandatory
    /// PRAGMAs and apply embedded migrations.
    pub fn open(path: &Path) -> Result<Self, StorageError> {
        let conn = Connection::open(path)?;
        Self::configure(&conn)?;
        let db = Self {
            conn: Mutex::new(conn),
            path: Some(path.to_path_buf()),
        };
        super::migrations::apply(&db)?;
        Ok(db)
    }

    /// Open an in-memory database (tests / ephemeral caches).
    pub fn open_in_memory() -> Result<Self, StorageError> {
        let conn = Connection::open_in_memory()?;
        Self::configure(&conn)?;
        let db = Self {
            conn: Mutex::new(conn),
            path: None,
        };
        super::migrations::apply(&db)?;
        Ok(db)
    }

    /// The database file path, when this database is a file.
    pub fn path(&self) -> Option<&std::path::Path> {
        self.path.as_deref()
    }

    fn configure(conn: &Connection) -> Result<(), StorageError> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "secure_delete", "ON")?;
        Ok(())
    }

    /// Run `f` with the connection lock held.
    pub fn with_conn<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        let guard = self
            .conn
            .lock()
            .map_err(|p| StorageError::Invariant(format!("connection mutex poisoned: {p}")))?;
        f(&guard)
    }

    /// Query the current values of LBAP-mandatory PRAGMAs.
    pub fn pragmas(&self) -> Result<PragmaSnapshot, StorageError> {
        self.with_conn(|conn| {
            let journal: String = conn.query_row("PRAGMA journal_mode;", [], |r| r.get(0))?;
            let sync: i64 = conn.query_row("PRAGMA synchronous;", [], |r| r.get(0))?;
            let secure: i64 = conn.query_row("PRAGMA secure_delete;", [], |r| r.get(0))?;
            let fk: i64 = conn.query_row("PRAGMA foreign_keys;", [], |r| r.get(0))?;
            Ok(PragmaSnapshot {
                journal_mode: journal,
                synchronous: sync,
                secure_delete: secure == 1,
                foreign_keys: fk == 1,
            })
        })
    }
}

/// Values observed from `PRAGMA` after opening a database.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PragmaSnapshot {
    pub journal_mode: String,
    pub synchronous: i64,
    pub secure_delete: bool,
    pub foreign_keys: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_memory_db_has_mandatory_pragmas() {
        let db = Db::open_in_memory().expect("open in-memory");
        let p = db.pragmas().expect("pragmas");
        assert_eq!(p.journal_mode, "memory", "in-memory cannot be WAL");
        assert!(p.secure_delete);
        assert!(p.foreign_keys);
    }

    #[test]
    fn file_db_is_wal_and_persisted_migrations() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("lbap.sqlite");
        let db = Db::open(&path).expect("open file db");
        let p = db.pragmas().expect("pragmas");
        assert_eq!(p.journal_mode, "wal");
        assert!(p.secure_delete);
        assert_eq!(p.synchronous, 2, "synchronous=FULL");
        assert!(path.exists());
        // Reopening runs migrations idempotently.
        Db::open(&path).expect("reopen applies no duplicate migrations");
    }
}
