//! `ClusterStore` — the coordinator's lease plane on PostgreSQL
//! (M4-02, ADR-042). Single-use enrollment tokens, worker registry with
//! heartbeats, and fencing-token leases: strictly monotonic `fence`
//! values from a dedicated sequence, `guard_fence` as the side-effect
//! gate, TTL-based expiry with crash safety by monotonicity.
//!
//! Time fields are BIGINT epoch-milliseconds (see schema migration 003
//! for why). The coordinator is a deployment singleton; fencing exists
//! to protect against WORKER crashes and lease races, not
//! multi-coordinator HA.

use crate::PgStore;
use std::error::Error as StdError;

pub const WORKER_ACTIVE: &str = "active";
pub const WORKER_DRAINING: &str = "draining";
pub const WORKER_DRAINED: &str = "drained";

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// A registered worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerRow {
    pub id: String,
    pub name: String,
    pub capabilities: Vec<String>,
    pub status: String,
    pub last_seen_at: i64,
    pub enrolled_at: i64,
}

/// A live lease; `fence` is the side-effect token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseRow {
    pub resource: String,
    pub owner: String,
    pub fence: i64,
    pub expires_at: i64,
}

#[derive(Debug, thiserror::Error)]
pub enum ClusterError {
    #[error("enrollment token invalid, already used, or expired")]
    Enrollment,
    #[error("resource {0} is leased to another live holder")]
    InUse(String),
    #[error("worker {0} unknown or not active")]
    WorkerState(String),
    #[error("stale fence {fence} on {resource} — lease moved on or expired")]
    StaleFence { resource: String, fence: i64 },
    #[error("database: {0}")]
    Db(String),
}

impl From<tokio_postgres::Error> for ClusterError {
    fn from(e: tokio_postgres::Error) -> Self {
        // Flatten the source chain the same way storage_pg::pg_err does.
        let mut msg = e.to_string();
        let mut src: Option<&(dyn StdError + 'static)> = e.source();
        while let Some(s) = src {
            msg.push_str(&format!(" :: {s}"));
            src = s.source();
        }
        ClusterError::Db(msg)
    }
}

impl From<ClusterError> for storage::StorageError {
    fn from(e: ClusterError) -> Self {
        storage::StorageError::Invariant(e.to_string())
    }
}

fn worker_from_row(row: &tokio_postgres::Row) -> Result<WorkerRow, ClusterError> {
    let capabilities_raw: String = row.try_get(2).map_err(ClusterError::from)?;
    Ok(WorkerRow {
        id: row.try_get(0).map_err(ClusterError::from)?,
        name: row.try_get(1).map_err(ClusterError::from)?,
        capabilities: serde_json::from_str(&capabilities_raw)
            .map_err(|e| ClusterError::Db(format!("capabilities json: {e}")))?,
        status: row.try_get(3).map_err(ClusterError::from)?,
        last_seen_at: row.try_get(4).map_err(ClusterError::from)?,
        enrolled_at: row.try_get(5).map_err(ClusterError::from)?,
    })
}

fn lease_from_row(row: &tokio_postgres::Row) -> Result<LeaseRow, ClusterError> {
    Ok(LeaseRow {
        resource: row.try_get(0).map_err(ClusterError::from)?,
        owner: row.try_get(1).map_err(ClusterError::from)?,
        fence: row.try_get(2).map_err(ClusterError::from)?,
        expires_at: row.try_get(3).map_err(ClusterError::from)?,
    })
}

/// Namespace mirroring the store pattern (associated fns).
pub struct ClusterStore;

impl ClusterStore {
    // ---- enrollment tokens (admin side) ----

    /// Mint a single-use enrollment token valid for `ttl_ms`.
    pub fn create_enrollment_token(db: &PgStore, ttl_ms: i64) -> Result<String, ClusterError> {
        let token = format!("enroll-{}", uuid_like());
        let now = now_ms();
        db.with_client_err(move |c| {
            Box::pin(async move {
                c.execute(
                    "INSERT INTO cluster_enrollment_tokens (token, expires_at, created_at)
                     VALUES ($1, $2, $3)",
                    &[&token, &(now + ttl_ms), &now],
                )
                .await
                .map_err(ClusterError::from)?;
                Ok(token)
            })
        })
    }

    // ---- worker enrollment + heartbeat ----

    /// Enroll a worker by burning a single-use token. Idempotent per
    /// NAME: re-enrolling with a valid token refreshes the worker row
    /// (new id? NO — same name keeps its id, honest for re-install).
    pub fn enroll_worker(
        db: &PgStore,
        token: &str,
        name: &str,
        capabilities: &[String],
    ) -> Result<WorkerRow, ClusterError> {
        let token = token.to_string();
        let name = name.to_string();
        let caps = serde_json::to_string(&capabilities.to_vec())
            .map_err(|e| ClusterError::Db(format!("capabilities: {e}")))?;
        let now = now_ms();
        let worker_id = format!("worker-{}", uuid_like());
        db.with_client_err(move |c| {
            Box::pin(async move {
                c.batch_execute("BEGIN").await.map_err(ClusterError::from)?;
                // Burn the token atomically: UPDATE ... WHERE used_by IS
                // NULL AND expires_at > now — row-affected==1 means won.
                let burned = c
                    .execute(
                        "UPDATE cluster_enrollment_tokens
                         SET used_by = $1
                         WHERE token = $2 AND used_by IS NULL AND expires_at > $3",
                        &[&name, &token, &now],
                    )
                    .await
                    .map_err(ClusterError::from)?;
                if burned != 1 {
                    let _ = c.batch_execute("ROLLBACK").await;
                    return Err(ClusterError::Enrollment);
                }
                // Upsert the worker by unique name.
                let row = c
                    .query_one(
                        "INSERT INTO cluster_workers
                             (id, name, capabilities, status, last_seen_at, enrolled_at)
                         VALUES ($1, $2, $3, $4, $5, $5)
                         ON CONFLICT (name) DO UPDATE
                             SET capabilities = EXCLUDED.capabilities,
                                 status = $4,
                                 last_seen_at = $5,
                                 drained_at = NULL
                         RETURNING id, name, capabilities, status, last_seen_at, enrolled_at",
                        &[&worker_id, &name, &caps, &WORKER_ACTIVE, &now],
                    )
                    .await
                    .map_err(ClusterError::from)?;
                c.batch_execute("COMMIT")
                    .await
                    .map_err(ClusterError::from)?;
                worker_from_row(&row)
            })
        })
    }

    /// Stamp worker liveness; unknown workers are an error.
    pub fn heartbeat(db: &PgStore, worker_id: &str) -> Result<i64, ClusterError> {
        let worker_id = worker_id.to_string();
        let now = now_ms();
        db.with_client_err(move |c| {
            Box::pin(async move {
                let n = c
                    .execute(
                        "UPDATE cluster_workers SET last_seen_at = $1 WHERE id = $2",
                        &[&now, &worker_id],
                    )
                    .await
                    .map_err(ClusterError::from)?;
                if n != 1 {
                    return Err(ClusterError::WorkerState(worker_id));
                }
                Ok(now)
            })
        })
    }

    /// Fetch one worker.
    pub fn get_worker(db: &PgStore, worker_id: &str) -> Result<Option<WorkerRow>, ClusterError> {
        let worker_id = worker_id.to_string();
        db.with_client_err(move |c| {
            Box::pin(async move {
                let row = c
                    .query_opt(
                        "SELECT id, name, capabilities, status, last_seen_at, enrolled_at
                         FROM cluster_workers WHERE id = $1",
                        &[&worker_id],
                    )
                    .await
                    .map_err(ClusterError::from)?;
                row.as_ref().map(worker_from_row).transpose()
            })
        })
    }

    /// Drain: refuse new leases, let existing ones finish. Drained is
    /// terminal (drained_at stamped); an unknown worker is an error.
    pub fn drain(db: &PgStore, worker_id: &str) -> Result<String, ClusterError> {
        let worker_id = worker_id.to_string();
        db.with_client_err(move |c| {
            Box::pin(async move {
                let row = c
                    .query_opt(
                        "UPDATE cluster_workers
                         SET status = $1, drained_at = CASE WHEN $1 = $2 THEN drained_at ELSE NULL END
                         WHERE id = $3 AND status <> $4
                         RETURNING status",
                        &[&WORKER_DRAINING, &WORKER_DRAINED, &worker_id, &WORKER_DRAINED],
                    )
                    .await
                    .map_err(ClusterError::from)?;
                match row {
                    Some(r) => Ok(r.try_get(0).map_err(ClusterError::from)?),
                    None => Err(ClusterError::WorkerState(worker_id)),
                }
            })
        })
    }

    /// Complete a drain (worker finished its last lease).
    pub fn complete_drain(db: &PgStore, worker_id: &str) -> Result<(), ClusterError> {
        let worker_id = worker_id.to_string();
        let now = now_ms();
        db.with_client_err(move |c| {
            Box::pin(async move {
                let n = c
                    .execute(
                        "UPDATE cluster_workers
                         SET status = $1, drained_at = $2
                         WHERE id = $3 AND status = $4",
                        &[&WORKER_DRAINED, &now, &worker_id, &WORKER_DRAINING],
                    )
                    .await
                    .map_err(ClusterError::from)?;
                if n != 1 {
                    return Err(ClusterError::WorkerState(worker_id));
                }
                Ok(())
            })
        })
    }

    // ---- leases with fencing tokens ----

    /// Acquire (or re-acquire/renew) the lease on `resource` for
    /// `owner` until now+ttl_ms. Legitimate cases: resource free or
    /// expired, released, or ALREADY OURS (fence bumps). Refused when
    /// another worker holds it alive, or the owner worker is
    /// draining/drained. The returned fence is strictly monotonic per
    /// resource across the database lifetime (dedicated sequence).
    pub fn acquire_lease(
        db: &PgStore,
        resource: &str,
        owner: &str,
        ttl_ms: i64,
    ) -> Result<LeaseRow, ClusterError> {
        let resource = resource.to_string();
        let owner = owner.to_string();
        let now = now_ms();
        let expires = now + ttl_ms;
        db.with_client_err(move |c| {
            Box::pin(async move {
                c.batch_execute("BEGIN").await.map_err(ClusterError::from)?;
                // Owner must be an ACTIVE worker (draining/drained/unknown
                // refused). Enforced inside the transaction.
                let owner_status: Option<String> = c
                    .query_opt(
                        "SELECT status FROM cluster_workers WHERE id = $1",
                        &[&owner],
                    )
                    .await
                    .map_err(ClusterError::from)?
                    .map(|r| r.try_get(0).map_err(ClusterError::from))
                    .transpose()?;
                if owner_status.as_deref() != Some(WORKER_ACTIVE) {
                    let _ = c.batch_execute("ROLLBACK").await;
                    return Err(ClusterError::WorkerState(owner));
                }
                let existing = c
                    .query_opt(
                        "SELECT resource, owner, fence, expires_at, released_at
                         FROM cluster_leases WHERE resource = $1",
                        &[&resource],
                    )
                    .await
                    .map_err(ClusterError::from)?;
                let lease = match existing {
                    None => {
                        // Free: insert with a fresh fence.
                        let row = c
                            .query_one(
                                "INSERT INTO cluster_leases (resource, owner, fence, expires_at)
                                 VALUES ($1, $2, nextval('cluster_fence_seq'), $3)
                                 RETURNING resource, owner, fence, expires_at",
                                &[&resource, &owner, &expires],
                            )
                            .await
                            .map_err(ClusterError::from)?;
                        lease_from_row(&row)?
                    }
                    Some(row) => {
                        let (cur_owner, cur_fence, cur_expires, released): (
                            String,
                            i64,
                            i64,
                            Option<i64>,
                        ) = (
                            row.try_get(1).map_err(ClusterError::from)?,
                            row.try_get(2).map_err(ClusterError::from)?,
                            row.try_get(3).map_err(ClusterError::from)?,
                            row.try_get(4).map_err(ClusterError::from)?,
                        );
                        let reacquirable =
                            released.is_some() || cur_expires <= now || cur_owner == owner;
                        if !reacquirable {
                            let _ = c.batch_execute("ROLLBACK").await;
                            return Err(ClusterError::InUse(resource));
                        }
                        // Bump the fence EVEN for same-owner renewals? NO —
                        // renew_lease() keeps the fence for the live
                        // holder; acquire by an expired/release/stale
                        // path bumps it via the sequence.
                        if cur_owner == owner && released.is_none() && cur_expires > now {
                            // Live re-entrant acquire keeps the fence.
                            c.batch_execute("COMMIT")
                                .await
                                .map_err(ClusterError::from)?;
                            return Ok(LeaseRow {
                                resource,
                                owner: cur_owner,
                                fence: cur_fence,
                                expires_at: cur_expires,
                            });
                        }
                        let row = c
                            .query_one(
                                "UPDATE cluster_leases
                                 SET owner = $2, fence = nextval('cluster_fence_seq'),
                                     expires_at = $3, released_at = NULL
                                 WHERE resource = $1
                                 RETURNING resource, owner, fence, expires_at",
                                &[&resource, &owner, &expires],
                            )
                            .await
                            .map_err(ClusterError::from)?;
                        lease_from_row(&row)?
                    }
                };
                c.batch_execute("COMMIT")
                    .await
                    .map_err(ClusterError::from)?;
                Ok(lease)
            })
        })
    }

    /// Renew a live lease WITHOUT bumping the fence (the holder keeps
    /// its side-effect token). Only the recorded owner at the recorded
    /// fence may renew, and only while the lease is alive.
    pub fn renew_lease(
        db: &PgStore,
        resource: &str,
        owner: &str,
        fence: i64,
        ttl_ms: i64,
    ) -> Result<LeaseRow, ClusterError> {
        let resource = resource.to_string();
        let owner = owner.to_string();
        let now = now_ms();
        let expires = now + ttl_ms;
        db.with_client_err(move |c| {
            Box::pin(async move {
                let row = c
                    .query_opt(
                        "UPDATE cluster_leases
                         SET expires_at = $4
                         WHERE resource = $1 AND owner = $2 AND fence = $3
                               AND released_at IS NULL AND expires_at > $5
                         RETURNING resource, owner, fence, expires_at",
                        &[&resource, &owner, &fence, &expires, &now],
                    )
                    .await
                    .map_err(ClusterError::from)?;
                match row {
                    Some(r) => lease_from_row(&r),
                    None => Err(ClusterError::StaleFence { resource, fence }),
                }
            })
        })
    }

    /// Release a live lease (row kept, released_at stamped; fence
    /// preserved for history). Only the recorded holder may release.
    pub fn release_lease(
        db: &PgStore,
        resource: &str,
        owner: &str,
        fence: i64,
    ) -> Result<(), ClusterError> {
        let resource = resource.to_string();
        let owner = owner.to_string();
        let now = now_ms();
        db.with_client_err(move |c| {
            Box::pin(async move {
                let n = c
                    .execute(
                        "UPDATE cluster_leases
                         SET released_at = $4
                         WHERE resource = $1 AND owner = $2 AND fence = $3
                               AND released_at IS NULL",
                        &[&resource, &owner, &fence, &now],
                    )
                    .await
                    .map_err(ClusterError::from)?;
                if n != 1 {
                    return Err(ClusterError::StaleFence { resource, fence });
                }
                Ok(())
            })
        })
    }

    /// THE side-effect gate: is (resource, fence) still the valid
    /// holder? A worker must call this before executing (or reporting)
    /// any effect keyed to the lease. Returns true exactly when the
    /// lease row still carries this fence, is unreleased, and unexpired.
    pub fn guard_fence(db: &PgStore, resource: &str, fence: i64) -> Result<bool, ClusterError> {
        let resource = resource.to_string();
        let now = now_ms();
        db.with_client_err(move |c| {
            Box::pin(async move {
                let n = c
                    .query_one(
                        "SELECT COUNT(*)::BIGINT FROM cluster_leases
                         WHERE resource = $1 AND fence = $2
                               AND released_at IS NULL AND expires_at > $3",
                        &[&resource, &fence, &now],
                    )
                    .await
                    .map_err(ClusterError::from)?
                    .get::<_, i64>(0);
                Ok(n == 1)
            })
        })
    }

    /// The current lease on a resource, if any (diagnostics).
    pub fn get_lease(db: &PgStore, resource: &str) -> Result<Option<LeaseRow>, ClusterError> {
        let resource = resource.to_string();
        db.with_client_err(move |c| {
            Box::pin(async move {
                let row = c
                    .query_opt(
                        "SELECT resource, owner, fence, expires_at
                         FROM cluster_leases WHERE resource = $1",
                        &[&resource],
                    )
                    .await
                    .map_err(ClusterError::from)?;
                row.as_ref().map(lease_from_row).transpose()
            })
        })
    }
}

/// 96-bit random hex id WITHOUT adding a uuid dependency to this crate
/// (uuid lives in core-domain; the coordinator worker ids are opaque
/// strings — getrandom is already in the workspace via core-domain).
fn uuid_like() -> String {
    use std::fmt::Write as _;
    let mut bytes = [0u8; 12];
    getrandom::fill(&mut bytes).expect("system RNG");
    let mut s = String::with_capacity(24);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}
