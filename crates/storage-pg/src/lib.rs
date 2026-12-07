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
use std::sync::Arc;

pub mod cluster;
pub mod events;
pub mod iam;
pub mod runs;
pub mod schema; // tests read MIGRATIONS.len()

pub use cluster::ClusterStore;
pub use events::PgEventStore;
pub use iam::IamStore;
pub use runs::PgRunStore;

pub(crate) type BoxFut<'a, T, E = storage::StorageError> =
    Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'a>>;

/// A connected PostgreSQL store. Cloneable (shares the worker thread).
///
/// THREADING MODEL (hardened in M4-02): a dedicated OS thread drives a
/// private current-thread runtime that owns the client and the
/// connection driver; callers hand closures over a job queue and block
/// on a std reply channel. This works from ANY context — plain sync
/// code, tokio worker threads, spawn_blocking pools — because the
/// calling thread never runs a runtime loop itself (`Runtime::block_on`
/// panics with "Cannot start a runtime from within a runtime" there).
#[derive(Clone)]
pub struct PgStore {
    inner: Arc<Inner>,
}

/// A unit of work for the dedicated PostgreSQL worker thread: hand it
/// the client, it runs the caller's future and replies on a side
/// channel (the reply sender is captured in the closure).
type Job = Box<dyn for<'c> FnOnce(&'c tokio_postgres::Client) -> BoxFut<'c, (), Never> + Send>;

/// A private error the worker thread never produces (replies travel on
/// a side channel); exists to satisfy the generic job signature.
enum Never {}

struct Inner {
    job_tx: std::sync::mpsc::Sender<Job>,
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
        let url = url.to_string();
        let (job_tx, job_rx) = std::sync::mpsc::channel::<Job>();
        let _worker = std::thread::Builder::new()
            .name("lbap-pg-worker".into())
            .spawn(move || {
                rt.block_on(async move {
                    let (client, connection) =
                        match tokio_postgres::connect(&url, tokio_postgres::NoTls).await {
                            Ok(pair) => pair,
                            Err(e) => {
                                eprintln!("pg connect: {e}");
                                return;
                            }
                        };
                    // The connection driver must be spawned or the
                    // client goes silent (tokio-postgres contract).
                    tokio::spawn(async move {
                        if let Err(e) = connection.await {
                            eprintln!("pg connection driver ended: {e}");
                        }
                    });
                    // Turn the std job queue into an async stream so the
                    // driver keeps running while we idle.
                    let (jtx, mut jrx) = tokio::sync::mpsc::unbounded_channel::<Job>();
                    std::thread::spawn(move || {
                        for job in job_rx {
                            if jtx.send(job).is_err() {
                                return;
                            }
                        }
                    });
                    while let Some(job) = jrx.recv().await {
                        job(&client).await;
                    }
                });
            })
            .map_err(|e| storage::StorageError::Invariant(format!("pg worker thread: {e}")))?;
        // Keep the handle; dropping it would detach (fine) but joining
        // at shutdown is tidier — store it for Drop.
        Ok(Self {
            inner: Arc::new(Inner { job_tx }),
        })
    }

    /// Drive a boxed async closure against the client, blocking until
    /// it completes. Works from any thread context (see the struct
    /// docs). Public escape hatch: the parity tests (TRUNCATE, raw
    /// payload forensics) and the M4-02 coordinator use it for the few
    /// calls outside the typed store surface.
    pub fn with_client<T: Send + 'static>(
        &self,
        f: impl for<'c> FnOnce(&'c tokio_postgres::Client) -> BoxFut<'c, T> + Send + 'static,
    ) -> Result<T, storage::StorageError> {
        self.with_client_err(f)
    }

    /// Same escape hatch with a CALLER-chosen error type — the cluster
    /// store keeps typed errors (Enrollment / StaleFence / …) instead
    /// of flattening to `StorageError`.
    pub fn with_client_err<T: Send + 'static, E: Send + 'static>(
        &self,
        f: impl for<'c> FnOnce(&'c tokio_postgres::Client) -> BoxFut<'c, T, E> + Send + 'static,
    ) -> Result<T, E> {
        let (reply_tx, reply_rx) = std::sync::mpsc::channel::<Result<T, E>>();
        // HRTB: the job takes &Client with an anonymous lifetime and
        // returns a future borrowing it; the reply value travels on the
        // side channel.
        // Reply path: (tx, T) — the job sends its result to the
        // caller's thread, which blocks on the std receiver.
        let job: Job = Box::new(move |client: &tokio_postgres::Client| {
            Box::pin(async move {
                let out = f(client).await;
                let _ = reply_tx.send(out);
                Ok::<(), Never>(())
            }) as BoxFut<'_, (), Never>
        });
        self.inner.job_tx.send(job).expect("pg worker thread alive");
        reply_rx.recv().expect("pg worker replied")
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
