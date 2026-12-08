//! Run-dispatch supervisor (M5-03 / DEBT-03, ADR-049): the piece that
//! PICKS a queued run and STREAMS the assignment to a subscribed
//! worker over the existing mTLS lease plane.
//!
//! Honest shape: a registry of live subscribers (filled by the
//! `WatchDispatches` gRPC handler, drained on disconnect), a BUSY set
//! of claims awaiting a fence-quoted report, and an EXPLICITLY-SPAWNED
//! dispatch loop. Every tick: expired busy claims are REQUEUED
//! (`provisioning -> queued` — safe by fences: the old worker's late
//! report quotes the old fence and is rejected), then each idle
//! subscriber gets one `claim_next_run` push. The gRPC server does
//! NOT secretly supervise — the deployer starts the loop with its own
//! interval.
//!
//! Known limit (ADR-049 §3): a worker that reported `running` and then
//! died leaves its run in `running`; mid-run liveness is future work.
//! The provisioning phase — every dispatch decision — is fully covered.

use crate::pb::DispatchAssignment;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use storage_pg::PgStore;
use tokio::sync::mpsc;

/// The wire item type for the watch stream (tonic requires
/// Result<T, Status> items on server streams).
type AssignmentItem = Result<DispatchAssignment, tonic::Status>;

/// One subscribed worker's mailbox. The gRPC handler owns the
/// receiver; the hub pushes through the sender.
struct Subscriber {
    tx: mpsc::Sender<AssignmentItem>,
}

/// An outstanding claim: dispatched but not yet (terminally) reported.
#[derive(Clone)]
struct BusyClaim {
    run_id: String,
    fence: i64,
    expires_at: i64,
    /// The worker reported `running` — the claim is now long-lived and
    /// waits for the TERMINAL report only; never requeued (ADR-049 §3).
    running_reported: bool,
}

/// The dispatch hub. Lives in `CoordinatorState`; shared by the watch
/// handler, the report handler, and the loop.
pub struct DispatchHub {
    pg: Arc<PgStore>,
    /// TTL minted on every claim (the lease expiry the worker sees).
    claim_ttl_ms: i64,
    subs: Mutex<HashMap<String, Subscriber>>,
    busy: Mutex<HashMap<String, BusyClaim>>,
}

impl DispatchHub {
    pub fn new(pg: Arc<PgStore>, claim_ttl_ms: i64) -> Self {
        Self {
            pg,
            claim_ttl_ms,
            subs: Mutex::new(HashMap::new()),
            busy: Mutex::new(HashMap::new()),
        }
    }

    /// Register a worker's mailbox (the watch handler). A worker that
    /// re-subscribes (reconnect after a drop) replaces its old mailbox;
    /// busy state survives — the claim is the supervisor's truth, not
    /// the socket.
    pub fn subscribe(&self, worker_id: &str) -> mpsc::Receiver<AssignmentItem> {
        let (tx, rx) = mpsc::channel(16);
        self.subs
            .lock()
            .expect("subs mutex poisoned")
            .insert(worker_id.to_string(), Subscriber { tx });
        rx
    }

    /// Remove a subscriber (watch stream ended).
    pub fn unsubscribe(&self, worker_id: &str) {
        self.subs
            .lock()
            .expect("subs mutex poisoned")
            .remove(worker_id);
    }

    /// Busy claim for a worker, if any (the report handler verifies
    /// the worker quotes the run it was actually dispatched).
    #[must_use]
    pub fn busy_claim(&self, worker_id: &str) -> Option<(String, i64)> {
        self.busy
            .lock()
            .expect("busy mutex poisoned")
            .get(worker_id)
            .map(|b| (b.run_id.clone(), b.fence))
    }

    /// A terminal report arrived: settle the busy entry.
    pub fn settle_busy(&self, worker_id: &str) {
        self.busy
            .lock()
            .expect("busy mutex poisoned")
            .remove(worker_id);
    }

    /// One supervision tick: requeue expired provisioning claims,
    /// reclaim expired `running` claims (run-level watchdog,
    /// ADR-052), then push claims to idle subscribers. Returns
    /// (requeued, recovered, dispatched) — observable for tests and
    /// logs.
    pub fn tick(&self) -> (usize, usize, usize) {
        let now = chrono::Utc::now().timestamp_millis();
        // 1a) Requeue expired provisioning claims. SAFE by fences: the
        //    run returns to `queued`; the old worker's report quotes
        //    the OLD fence and is rejected as StaleFence. Only the
        //    fence-verified holder's claim can be requeued.
        let mut requeued = 0;
        let expired: Vec<(String, BusyClaim)> = self
            .busy
            .lock()
            .expect("busy mutex poisoned")
            .iter()
            .filter(|(_, b)| b.expires_at <= now && !b.running_reported)
            .map(|(w, b)| (w.clone(), b.clone()))
            .collect();
        for (worker_id, claim) in expired {
            if storage_pg::cluster::ClusterStore::requeue_stale_claim(
                &self.pg,
                &claim.run_id,
                &worker_id,
                claim.fence,
            )
            .is_ok()
            {
                requeued += 1;
            }
            self.busy
                .lock()
                .expect("busy mutex poisoned")
                .remove(&worker_id);
        }
        // 1b) The run-level watchdog (ADR-052): a claim that reported
        //    `running` and whose hub snapshot expired goes through
        //    `reclaim_expired_running` — the DB lease is the single
        //    truth. Ok(false) = the worker heartbeated (lease renewed
        //    via RenewLease, hub refreshed by the hook): the claim
        //    stays. Ok(true) = the run was interrupted and the lease
        //    deleted: settle. StaleFence = the lease moved on or is
        //    gone: the routing entry is meaningless, settle. Other
        //    errors (e.g. a PG hiccup): keep the entry, retry next
        //    tick — never a silent drop.
        let mut recovered = 0;
        let running_expired: Vec<(String, BusyClaim)> = self
            .busy
            .lock()
            .expect("busy mutex poisoned")
            .iter()
            .filter(|(_, b)| b.expires_at <= now && b.running_reported)
            .map(|(w, b)| (w.clone(), b.clone()))
            .collect();
        for (worker_id, claim) in running_expired {
            match storage_pg::cluster::ClusterStore::reclaim_expired_running(
                &self.pg,
                &claim.run_id,
                &worker_id,
                claim.fence,
            ) {
                Ok(true) => {
                    recovered += 1;
                    self.busy
                        .lock()
                        .expect("busy mutex poisoned")
                        .remove(&worker_id);
                }
                Ok(false) => {}
                Err(storage_pg::cluster::ClusterError::StaleFence { .. }) => {
                    self.busy
                        .lock()
                        .expect("busy mutex poisoned")
                        .remove(&worker_id);
                }
                Err(_) => {}
            }
        }
        // 2) Dispatch to idle subscribers (one claim per idle worker).
        let mut dispatched = 0;
        let idle: Vec<String> = {
            let busy = self.busy.lock().expect("busy mutex poisoned");
            let subs = self.subs.lock().expect("subs mutex poisoned");
            subs.keys()
                .filter(|w| !busy.contains_key(*w))
                .cloned()
                .collect()
        };
        for worker_id in idle {
            // Draining/drained workers are refused by claim_next_run
            // itself (the active-worker rule); a refusal just means
            // "skip this worker this tick".
            let claim = match storage_pg::cluster::ClusterStore::claim_next_run(
                &self.pg,
                &worker_id,
                self.claim_ttl_ms,
            ) {
                Ok(Some(c)) => c,
                Ok(None) => break, // queue drained — stop the tick
                Err(_) => continue,
            };
            let assignment = DispatchAssignment {
                run_id: claim.run_id.clone(),
                resource: claim.resource.clone(),
                task: claim.task.clone().unwrap_or_default(),
                fence: claim.fence,
                expires_at_ms: claim.expires_at,
            };
            enum Send {
                Ok,
                Dead,
                Full,
            }
            let sent = {
                let subs = self.subs.lock().expect("subs mutex poisoned");
                match subs.get(&worker_id) {
                    None => Send::Dead,
                    Some(s) => match s.tx.try_send(Ok(assignment)) {
                        Ok(()) => Send::Ok,
                        Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => Send::Dead,
                        Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => Send::Full,
                    },
                }
            };
            match sent {
                // Dead mailbox: prune — a disconnected worker must not
                // hold a subscription slot forever.
                Send::Dead => {
                    self.subs
                        .lock()
                        .expect("subs mutex poisoned")
                        .remove(&worker_id);
                }
                // Full mailbox (16 deep = severe backpressure): skip
                // WITHOUT marking busy — the next tick retries.
                Send::Full => continue,
                Send::Ok => {
                    self.busy.lock().expect("busy mutex poisoned").insert(
                        worker_id.clone(),
                        BusyClaim {
                            run_id: claim.run_id,
                            fence: claim.fence,
                            expires_at: claim.expires_at,
                            running_reported: false,
                        },
                    );
                    dispatched += 1;
                }
            }
        }
        (requeued, recovered, dispatched)
    }

    /// The worker reported `running`: the claim becomes long-lived
    /// (terminal-report wait), never requeued.
    pub fn mark_running(&self, worker_id: &str) {
        if let Some(b) = self
            .busy
            .lock()
            .expect("busy mutex poisoned")
            .get_mut(worker_id)
        {
            b.running_reported = true;
        }
    }

    /// The generic `RenewLease` RPC renewed a `run:<id>` lease
    /// (ADR-052 §4): refresh the hub's routing snapshot so the
    /// watchdog tick only probes claims whose snapshot ALSO expired.
    /// The DB lease stays the single truth — a missed refresh just
    /// costs one probe, never a wrong reclaim.
    pub fn refresh_running(&self, worker_id: &str, expires_at: i64) {
        if let Some(b) = self
            .busy
            .lock()
            .expect("busy mutex poisoned")
            .get_mut(worker_id)
        {
            if b.running_reported {
                b.expires_at = expires_at;
            }
        }
    }
}

/// Spawn the supervisor loop. The deployer owns the interval; the
/// server itself never supervises secretly.
pub fn spawn_loop(hub: Arc<DispatchHub>, interval: Duration) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            let _ = hub.tick();
        }
    })
}
