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

/// A dispatch claim (ADR-049): the run was atomically flipped
/// `queued -> provisioning` and a fence lease minted on `run:<id>` in
/// the SAME transaction — crash-safe by construction.
#[derive(Debug, Clone)]
pub struct Claim {
    pub run_id: String,
    pub task: Option<String>,
    pub resource: String,
    pub fence: i64,
    pub expires_at: i64,
}

/// The lease resource for a run dispatch.
#[must_use]
pub fn run_resource(run_id: &str) -> String {
    format!("run:{run_id}")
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
    /// Claim the next queued run for `worker_id` (ADR-049 §2): ONE
    /// transaction — `SELECT ... FOR UPDATE SKIP LOCKED` picks the
    /// oldest queued run, flips it to `provisioning`, and mints the
    /// per-resource monotonic fence lease on `run:<id>` (reusing
    /// `acquire_lease`'s active-worker rule). Empty queue -> `None`.
    pub fn claim_next_run(
        db: &PgStore,
        worker_id: &str,
        ttl_ms: i64,
    ) -> Result<Option<Claim>, ClusterError> {
        let worker = worker_id.to_string();
        let now = now_ms();
        let expires = now + ttl_ms;
        db.with_client_err(move |c| {
            Box::pin(async move {
                c.batch_execute("BEGIN").await.map_err(ClusterError::from)?;
                let picked: Option<(String, Option<String>)> = c
                    .query_opt(
                        "SELECT id, task FROM runs
                         WHERE run_status = 'queued'
                         ORDER BY created_at
                         LIMIT 1
                         FOR UPDATE SKIP LOCKED",
                        &[],
                    )
                    .await
                    .map_err(ClusterError::from)?
                    .map(|r| {
                        Ok::<_, ClusterError>((
                            r.try_get(0).map_err(ClusterError::from)?,
                            r.try_get(1).map_err(ClusterError::from)?,
                        ))
                    })
                    .transpose()?;
                let Some((run_id, task)) = picked else {
                    c.batch_execute("COMMIT")
                        .await
                        .map_err(ClusterError::from)?;
                    return Ok(None);
                };
                let resource = run_resource(&run_id);
                // Owner must be ACTIVE (reuse acquire_lease's rule).
                let owner_status: Option<String> = c
                    .query_opt(
                        "SELECT status FROM cluster_workers WHERE id = $1",
                        &[&worker],
                    )
                    .await
                    .map_err(ClusterError::from)?
                    .map(|r| r.try_get(0).map_err(ClusterError::from))
                    .transpose()?;
                if owner_status.as_deref() != Some(WORKER_ACTIVE) {
                    let _ = c.batch_execute("ROLLBACK").await;
                    return Err(ClusterError::WorkerState(worker));
                }
                // Flip the state INSIDE the claim transaction.
                let now_rfc = chrono::Utc::now().to_rfc3339();
                c.execute(
                    "UPDATE runs SET run_status = 'provisioning', updated_at = $1 WHERE id = $2",
                    &[&now_rfc, &run_id],
                )
                .await
                .map_err(ClusterError::from)?;
                // Mint the fence lease: fresh resource -> INSERT;
                // released/expired -> re-mint with a bumped fence;
                // a LIVE lease on a queued run is an invariant breach.
                let existing = c
                    .query_opt(
                        "SELECT owner, fence, expires_at, released_at
                         FROM cluster_leases WHERE resource = $1",
                        &[&resource],
                    )
                    .await
                    .map_err(ClusterError::from)?;
                let fence = match existing {
                    None => {
                        let row = c
                            .query_one(
                                "INSERT INTO cluster_leases (resource, owner, fence, expires_at)
                                 VALUES ($1, $2, nextval('cluster_fence_seq'), $3)
                                 RETURNING fence",
                                &[&resource, &worker, &expires],
                            )
                            .await
                            .map_err(ClusterError::from)?;
                        row.try_get(0).map_err(ClusterError::from)?
                    }
                    Some(row) => {
                        let (_owner, _fence, old_expires, released): (
                            String,
                            i64,
                            i64,
                            Option<i64>,
                        ) = (
                            row.try_get(0).map_err(ClusterError::from)?,
                            row.try_get(1).map_err(ClusterError::from)?,
                            row.try_get(2).map_err(ClusterError::from)?,
                            row.try_get(3).map_err(ClusterError::from)?,
                        );
                        if released.is_none() && old_expires > now {
                            let _ = c.batch_execute("ROLLBACK").await;
                            return Err(ClusterError::InUse(resource));
                        }
                        let row = c
                            .query_one(
                                "UPDATE cluster_leases
                                 SET owner = $2, fence = nextval('cluster_fence_seq'),
                                     expires_at = $3, released_at = NULL
                                 WHERE resource = $1
                                 RETURNING fence",
                                &[&resource, &worker, &expires],
                            )
                            .await
                            .map_err(ClusterError::from)?;
                        row.try_get(0).map_err(ClusterError::from)?
                    }
                };
                c.batch_execute("COMMIT")
                    .await
                    .map_err(ClusterError::from)?;
                Ok(Some(Claim {
                    run_id,
                    task,
                    resource,
                    fence,
                    expires_at: expires,
                }))
            })
        })
    }

    /// Requeue a STALE claim (ADR-049 §3): only the fence-verified
    /// holder's expired claim on a STILL-PROVISIONING run may flip it
    /// back to `queued` (and drop the lease). A run already reported
    /// `running` is NEVER requeued — mid-run liveness is out of scope
    /// (ADR-049 §3 known limit).
    pub fn requeue_stale_claim(
        db: &PgStore,
        run_id: &str,
        worker_id: &str,
        fence: i64,
    ) -> Result<(), ClusterError> {
        let resource = run_resource(run_id);
        let run = run_id.to_string();
        let worker = worker_id.to_string();
        let now = now_ms();
        db.with_client_err(move |c| {
            Box::pin(async move {
                c.batch_execute("BEGIN").await.map_err(ClusterError::from)?;
                let lease = c
                    .query_opt(
                        "SELECT owner, fence, expires_at, released_at
                         FROM cluster_leases WHERE resource = $1",
                        &[&resource],
                    )
                    .await
                    .map_err(ClusterError::from)?;
                let valid_expired = matches!(
                    lease.map(|r| (
                        r.try_get::<_, String>(0),
                        r.try_get::<_, i64>(1),
                        r.try_get::<_, i64>(2),
                        r.try_get::<_, Option<i64>>(3)
                    )),
                    Some((Ok(o), Ok(f), Ok(ex), Ok(rel)))
                        if o == worker && f == fence && rel.is_none() && ex <= now
                );
                if !valid_expired {
                    let _ = c.batch_execute("ROLLBACK").await;
                    return Err(ClusterError::StaleFence { resource, fence });
                }
                let status: String = c
                    .query_one("SELECT run_status FROM runs WHERE id = $1", &[&run])
                    .await
                    .map_err(ClusterError::from)?
                    .try_get(0)
                    .map_err(ClusterError::from)?;
                if status != "provisioning" {
                    let _ = c.batch_execute("ROLLBACK").await;
                    return Err(ClusterError::InUse(format!(
                        "run {run} is {status}; only provisioning claims requeue"
                    )));
                }
                let now_rfc = chrono::Utc::now().to_rfc3339();
                c.execute(
                    "UPDATE runs SET run_status = 'queued', is_done = 0, updated_at = $1 WHERE id = $2",
                    &[&now_rfc, &run],
                )
                .await
                .map_err(ClusterError::from)?;
                c.execute("DELETE FROM cluster_leases WHERE resource = $1", &[&resource])
                    .await
                    .map_err(ClusterError::from)?;
                c.batch_execute("COMMIT").await.map_err(ClusterError::from)?;
                Ok(())
            })
        })
    }

    /// Run-level watchdog (ADR-052): reclaim a `running` run whose
    /// lease expired — the ADR-049 §3 follow-up. ONE transaction: the
    /// lease must still be owned by (`worker_id`, `fence`) and
    /// unreleased; unexpired -> `Ok(false)` (worker alive, stand
    /// down); expired -> the run row must be `running`, the state
    /// machine applies `running -> interrupted` (PSD §4), `is_done`
    /// is set and the lease is DELETED in the same tx -> `Ok(true)`.
    /// A missing/moved lease is `StaleFence` — never a silent rewrite.
    /// `interrupted` is terminal: nothing is blindly requeued; the
    /// recovery flow owns what happens next.
    pub fn reclaim_expired_running(
        db: &PgStore,
        run_id: &str,
        worker_id: &str,
        fence: i64,
    ) -> Result<bool, ClusterError> {
        let resource = run_resource(run_id);
        let run = run_id.to_string();
        let worker = worker_id.to_string();
        let now = now_ms();
        db.with_client_err(move |c| {
            Box::pin(async move {
                c.batch_execute("BEGIN").await.map_err(ClusterError::from)?;
                let lease = c
                    .query_opt(
                        "SELECT owner, fence, expires_at, released_at
                         FROM cluster_leases WHERE resource = $1",
                        &[&resource],
                    )
                    .await
                    .map_err(ClusterError::from)?;
                let (owner, lfence, expires_at, released) = match lease {
                    Some(r) => {
                        let o: String = r.try_get(0).map_err(ClusterError::from)?;
                        let f: i64 = r.try_get(1).map_err(ClusterError::from)?;
                        let ex: i64 = r.try_get(2).map_err(ClusterError::from)?;
                        let rel: Option<i64> = r.try_get(3).map_err(ClusterError::from)?;
                        (o, f, ex, rel)
                    }
                    None => {
                        let _ = c.batch_execute("ROLLBACK").await;
                        return Err(ClusterError::StaleFence { resource, fence });
                    }
                };
                if owner != worker || lfence != fence || released.is_some() {
                    let _ = c.batch_execute("ROLLBACK").await;
                    return Err(ClusterError::StaleFence { resource, fence });
                }
                if expires_at > now {
                    c.batch_execute("COMMIT").await.map_err(ClusterError::from)?;
                    return Ok(false);
                }
                let status: String = c
                    .query_one("SELECT run_status FROM runs WHERE id = $1", &[&run])
                    .await
                    .map_err(ClusterError::from)?
                    .try_get(0)
                    .map_err(ClusterError::from)?;
                let mut state = match status.parse::<core_domain::RunState>() {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = c.batch_execute("ROLLBACK").await;
                        return Err(ClusterError::InUse(format!("run {run}: {e}")));
                    }
                };
                if state.transition(core_domain::RunState::Interrupted).is_err() {
                    let _ = c.batch_execute("ROLLBACK").await;
                    return Err(ClusterError::InUse(format!(
                        "run {run} is {status}; the watchdog only interrupts running runs"
                    )));
                }
                let now_rfc = chrono::Utc::now().to_rfc3339();
                c.execute(
                    "UPDATE runs SET run_status = 'interrupted', is_done = 1, updated_at = $1 WHERE id = $2",
                    &[&now_rfc, &run],
                )
                .await
                .map_err(ClusterError::from)?;
                c.execute("DELETE FROM cluster_leases WHERE resource = $1", &[&resource])
                    .await
                    .map_err(ClusterError::from)?;
                c.batch_execute("COMMIT").await.map_err(ClusterError::from)?;
                Ok(true)
            })
        })
    }

    /// Apply a fence-quoted dispatch report (ADR-049 §4): the lease
    /// must STILL be held by `worker_id` at `fence` (unreleased, not
    /// expired), then the graph-checked transition applies — `running`
    /// from provisioning; `completed`/`failed` from provisioning or
    /// running. Terminal outcomes delete the lease in the SAME
    /// transaction (no zombie lease can fence-block a re-run).
    pub fn apply_dispatch_result(
        db: &PgStore,
        run_id: &str,
        worker_id: &str,
        fence: i64,
        outcome: &str,
    ) -> Result<String, ClusterError> {
        let resource = run_resource(run_id);
        let run = run_id.to_string();
        let worker = worker_id.to_string();
        let outcome = outcome.to_string();
        let now = now_ms();
        db.with_client_err(move |c| {
            Box::pin(async move {
                c.batch_execute("BEGIN").await.map_err(ClusterError::from)?;
                let lease = c
                    .query_opt(
                        "SELECT owner, fence, expires_at, released_at
                         FROM cluster_leases WHERE resource = $1",
                        &[&resource],
                    )
                    .await
                    .map_err(ClusterError::from)?;
                let valid = matches!(
                    lease.map(|r| (
                        r.try_get::<_, String>(0),
                        r.try_get::<_, i64>(1),
                        r.try_get::<_, i64>(2),
                        r.try_get::<_, Option<i64>>(3)
                    )),
                    Some((Ok(o), Ok(f), Ok(ex), Ok(rel)))
                        if o == worker && f == fence && rel.is_none() && ex > now
                );
                if !valid {
                    let _ = c.batch_execute("ROLLBACK").await;
                    return Err(ClusterError::StaleFence { resource, fence });
                }
                let status: String = c
                    .query_one("SELECT run_status FROM runs WHERE id = $1", &[&run])
                    .await
                    .map_err(ClusterError::from)?
                    .try_get(0)
                    .map_err(ClusterError::from)?;
                let mut state = match status.parse::<core_domain::RunState>() {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = c.batch_execute("ROLLBACK").await;
                        return Err(ClusterError::InUse(format!("run {run}: {e}")));
                    }
                };
                let next = match outcome.as_str() {
                    "running" => core_domain::RunState::Running,
                    "completed" => core_domain::RunState::Completed,
                    "failed" => core_domain::RunState::Failed,
                    other => {
                        let _ = c.batch_execute("ROLLBACK").await;
                        return Err(ClusterError::InUse(format!(
                            "outcome '{other}' is not a dispatch report"
                        )));
                    }
                };
                if state.transition(next).is_err() {
                    let _ = c.batch_execute("ROLLBACK").await;
                    return Err(ClusterError::InUse(format!(
                        "run {run}: {status} -> {outcome} is not a legal transition"
                    )));
                }
                let is_done = i64::from(state.is_terminal());
                let new_status = state.to_string();
                let now_rfc = chrono::Utc::now().to_rfc3339();
                c.execute(
                    "UPDATE runs SET run_status = $1, is_done = $2, updated_at = $3 WHERE id = $4",
                    &[&new_status, &is_done, &now_rfc, &run],
                )
                .await
                .map_err(ClusterError::from)?;
                if is_done == 1 {
                    c.execute(
                        "DELETE FROM cluster_leases WHERE resource = $1",
                        &[&resource],
                    )
                    .await
                    .map_err(ClusterError::from)?;
                }
                c.batch_execute("COMMIT")
                    .await
                    .map_err(ClusterError::from)?;
                Ok(new_status)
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
