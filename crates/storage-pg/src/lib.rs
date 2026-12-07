//! LBAP v5.0 PostgreSQL adapter for the durable core (M4-01, ADR-041).
//!
//! Same shapes (`RunRow`, `EventEnvelope`, `Created<T>`, `StorageError`),
//! same semantics as the SQLite stores (graph-checked transitions,
//! idempotent create-or-get, independent result setters, ZDR purge) —
//! and the SAME canary redaction scrub applied before any payload
//! becomes durable, reusing `storage::redaction::scrub` so the M3
//! guarantee holds byte-for-byte on PostgreSQL.
//!
//! Desktop mode is untouched: this crate adds no dependency to
//! `storage` and nothing in the desktop startup path references it
//! (the M4-02 cluster coordinator opts in).
//!
//! Synchronous facade (ADR-041 §2): one `tokio-postgres::Client`
//! behind a `Mutex` inside a private runtime; every public method is
//! blocking. The M4-02 coordinator can shard per-agent clients when a
//! real caller needs pooled async.

use std::error::Error as StdError;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

pub mod events;
pub mod runs;
pub mod schema; // tests read MIGRATIONS.len()

pub use events::PgEventStore;
pub use runs::PgRunStore;

pub(crate) type BoxFut<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, storage::StorageError>> + Send + 'a>>;

/// A connected PostgreSQL store. Cloneable (shares the client).
#[derive(Clone)]
pub struct PgStore {
    inner: Arc<Inner>,
}

struct Inner {
    client: Mutex<tokio_postgres::Client>,
    rt: tokio::runtime::Runtime,
}

impl PgStore {
    /// Connect to `postgres://user:pass@host:port/db`. TLS is not
    /// attempted: cluster deployments put PostgreSQL on a private
    /// network and the M4-02 coordinator terminates auth itself.
    pub fn connect(url: &str) -> Result<Self, storage::StorageError> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| storage::StorageError::Invariant(format!("pg runtime: {e}")))?;
        let (client, connection) = rt
            .block_on(tokio_postgres::connect(url, tokio_postgres::NoTls))
            .map_err(|e| storage::StorageError::Invariant(format!("pg connect: {e}")))?;
        // The connection driver must be spawned or the client goes
        // silent (tokio-postgres contract).
        rt.spawn(async move {
            if let Err(e) = connection.await {
                eprintln!("pg connection driver ended: {e}");
            }
        });
        Ok(Self {
            inner: Arc::new(Inner {
                client: Mutex::new(client),
                rt,
            }),
        })
    }

    /// Drive a boxed async closure against the client, blocking until
    /// it completes. The client mutex is held for the whole call.
    /// Public escape hatch: the parity tests (TRUNCATE, raw payload
    /// forensics) and the M4-02 coordinator use it for the few calls
    /// outside the typed store surface.
    pub fn with_client<T: Send + 'static>(
        &self,
        f: impl for<'c> FnOnce(&'c tokio_postgres::Client) -> BoxFut<'c, T>,
    ) -> Result<T, storage::StorageError> {
        let guard = self
            .inner
            .client
            .lock()
            .map_err(|_| storage::StorageError::Invariant("pg client mutex poisoned".into()))?;
        self.inner.rt.block_on(f(&guard))
    }

    /// Apply embedded migrations idempotently. Each applied version is
    /// recorded in `schema_migrations` (mirrors the SQLite runner's
    /// contract); the DDL in `schema::MIGRATIONS` is the PostgreSQL
    /// equivalent of SQLite migrations 0001 (run_events) + 0002 (runs).
    pub fn migrate(&self) -> Result<Vec<i64>, storage::StorageError> {
        self.with_client(|c| {
            Box::pin(async move {
                c.execute(
                    "CREATE TABLE IF NOT EXISTS schema_migrations (
                         version    BIGINT PRIMARY KEY,
                         applied_at TEXT NOT NULL
                     )",
                    &[],
                )
                .await
                .map_err(pg_err)?;
                let mut applied = Vec::new();
                for (version, ddl) in schema::MIGRATIONS {
                    let have: i64 = c
                        .query_one(
                            "SELECT COUNT(*)::BIGINT FROM schema_migrations WHERE version = $1",
                            &[version],
                        )
                        .await
                        .map_err(pg_err)?
                        .get(0);
                    if have == 1 {
                        continue;
                    }
                    c.batch_execute(ddl).await.map_err(pg_err)?;
                    c.execute(
                        "INSERT INTO schema_migrations (version, applied_at) VALUES ($1, $2)",
                        &[version, &chrono::Utc::now().to_rfc3339()],
                    )
                    .await
                    .map_err(pg_err)?;
                    applied.push(*version);
                }
                Ok(applied)
            })
        })
    }

    /// Run the ZDR maintenance pass for PostgreSQL: `VACUUM ANALYZE`
    /// (the PG equivalent of the SQLite purge VACUUM) so deleted rows
    /// are not recoverable from dead tuples.
    pub fn zdr_maintenance(&self) -> Result<(), storage::StorageError> {
        self.with_client(|c| {
            Box::pin(async move {
                // VACUUM refuses to run inside a transaction block —
                // and PostgreSQL wraps EVERY simple-query message
                // (even multi-statement batch_execute) in one implicit
                // transaction. So each VACUUM must be its own message.
                c.batch_execute("VACUUM ANALYZE runs;")
                    .await
                    .map_err(pg_err)?;
                c.batch_execute("VACUUM ANALYZE run_events;")
                    .await
                    .map_err(pg_err)?;
                Ok(())
            })
        })
    }
}

/// Flatten a tokio-postgres error INCLUDING the DB's cause chain — a
/// bare "db error" hides the SQLSTATE and message a debugging human
/// needs (VACUUM-in-transaction, lock conflicts, type mismatches).
pub fn pg_err(e: tokio_postgres::Error) -> storage::StorageError {
    let mut msg = e.to_string();
    let mut src: Option<&(dyn StdError + 'static)> = e.source();
    while let Some(s) = src {
        msg.push_str(&format!(" :: {s}"));
        src = s.source();
    }
    storage::StorageError::Invariant(format!("postgres: {msg}"))
}
