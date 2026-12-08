//! LBAP v5.0 cluster coordinator + worker transport (M4-02, ADR-042).
//!
//! tonic gRPC over mTLS: the coordinator REQUIRES client certificates
//! (mutual TLS) — `serve` refuses to bind without a server identity and
//! CA, and `connect` refuses to dial without CA + client identity.
//! Enrollment tokens bootstrap trust once per worker out-of-band; the
//! DB-side enrollment semantics (single-use tokens, heartbeats,
//! fencing-token leases, drain) live in `storage_pg::cluster` and are
//! tested on REAL PostgreSQL; this crate adds the WIRE: typed gRPC
//! errors, mTLS bootstrap, and the service implementation backed by
//! `PgStore`.

pub mod pb {
    tonic::include_proto!("lbap.cluster.v1");
}

pub mod dispatch;
pub mod tls;

pub use tls::{client_identity, server_identity, ClientIdentity, IdentityPem, ServerIdentity};

use std::sync::Arc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::transport::Server;
use tonic::{Request, Response, Status};

use pb::cluster_coordinator_server::ClusterCoordinator;
use pb::{
    DrainReply, DrainRequest, Empty, EnrollReply, EnrollRequest, FenceReply, FenceRequest,
    HeartbeatReply, HeartbeatRequest, LeaseReply, LeaseRequest, ReleaseRequest, ReportRequest,
    WatchRequest,
};
use storage_pg::cluster::{ClusterError, ClusterStore, LeaseRow};
use storage_pg::PgStore;

/// Map typed store errors onto honest gRPC statuses:
/// bad token -> permission_denied; contention -> failed_precondition;
/// stale fence -> aborted (the caller's effect must NOT proceed);
/// bad worker state -> failed_precondition; everything else internal.
fn status_from(err: &ClusterError) -> Status {
    match err {
        ClusterError::Enrollment => Status::permission_denied(err.to_string()),
        ClusterError::InUse(_) => Status::failed_precondition(err.to_string()),
        ClusterError::StaleFence { .. } => Status::aborted(err.to_string()),
        ClusterError::WorkerState(_) => Status::failed_precondition(err.to_string()),
        ClusterError::Db(_) => Status::internal(err.to_string()),
    }
}

fn lease_reply(l: LeaseRow) -> LeaseReply {
    LeaseReply {
        resource: l.resource,
        worker_id: l.owner,
        fence: l.fence,
        expires_at_ms: l.expires_at,
    }
}

/// The coordinator service. Shares one `PgStore` (Mutex-serialized
/// client — ADR-041 §2) behind an Arc; per-request work is blocking on
/// the shared client, so handlers run via `tokio::task::spawn_blocking`
/// to keep the tonic runtime responsive.
#[derive(Clone)]
pub struct CoordinatorState {
    pub pg: Arc<PgStore>,
    /// The run-dispatch supervisor (ADR-049). The gRPC server never
    /// supervises secretly — the deployer spawns `dispatch::spawn_loop`
    /// with its own interval.
    pub hub: Arc<dispatch::DispatchHub>,
}

impl CoordinatorState {
    pub fn new(pg: Arc<PgStore>, claim_ttl_ms: i64) -> Self {
        let hub = Arc::new(dispatch::DispatchHub::new(Arc::clone(&pg), claim_ttl_ms));
        Self { pg, hub }
    }
}

pub struct ClusterCoordinatorSvc {
    state: CoordinatorState,
}

#[tonic::async_trait]
impl ClusterCoordinator for ClusterCoordinatorSvc {
    async fn enroll(
        &self,
        request: Request<EnrollRequest>,
    ) -> Result<Response<EnrollReply>, Status> {
        let req = request.into_inner();
        let pg = self.state.pg.clone();
        let name = req.name;
        if name.is_empty() || req.enrollment_token.is_empty() {
            return Err(Status::invalid_argument(
                "name and enrollment_token are required",
            ));
        }
        let caps = req.capabilities;
        let token = req.enrollment_token;
        let worker = tokio::task::spawn_blocking(move || {
            ClusterStore::enroll_worker(&pg, &token, &name, &caps)
        })
        .await
        .map_err(|e| Status::internal(format!("join: {e}")))?
        .map_err(|e| status_from(&e))?;
        Ok(Response::new(EnrollReply {
            worker_id: worker.id,
        }))
    }

    async fn heartbeat(
        &self,
        request: Request<HeartbeatRequest>,
    ) -> Result<Response<HeartbeatReply>, Status> {
        let req = request.into_inner();
        let pg = self.state.pg.clone();
        let worker_id = req.worker_id;
        let now = tokio::task::spawn_blocking(move || ClusterStore::heartbeat(&pg, &worker_id))
            .await
            .map_err(|e| Status::internal(format!("join: {e}")))?
            .map_err(|e| status_from(&e))?;
        Ok(Response::new(HeartbeatReply {
            server_time_ms: now,
        }))
    }

    async fn acquire_lease(
        &self,
        request: Request<LeaseRequest>,
    ) -> Result<Response<LeaseReply>, Status> {
        let req = request.into_inner();
        if req.resource.is_empty() || req.worker_id.is_empty() {
            return Err(Status::invalid_argument(
                "resource and worker_id are required",
            ));
        }
        if req.ttl_ms <= 0 {
            return Err(Status::invalid_argument("ttl_ms must be positive"));
        }
        let pg = self.state.pg.clone();
        let lease = tokio::task::spawn_blocking(move || {
            ClusterStore::acquire_lease(&pg, &req.resource, &req.worker_id, req.ttl_ms)
        })
        .await
        .map_err(|e| Status::internal(format!("join: {e}")))?
        .map_err(|e| status_from(&e))?;
        Ok(Response::new(lease_reply(lease)))
    }

    async fn renew_lease(
        &self,
        request: Request<FenceRequest>,
    ) -> Result<Response<LeaseReply>, Status> {
        let req = request.into_inner();
        if req.ttl_ms <= 0 {
            return Err(Status::invalid_argument("ttl_ms must be positive"));
        }
        // ADR-052 §4: kept out of the spawn_blocking closure — the
        // renewed-RUN-lease heartbeat hook below needs them.
        let renew_worker = req.worker_id.clone();
        let renew_is_run_lease = req.resource.starts_with("run:");
        let pg = self.state.pg.clone();
        let lease = tokio::task::spawn_blocking(move || {
            ClusterStore::renew_lease(&pg, &req.resource, &req.worker_id, req.fence, req.ttl_ms)
        })
        .await
        .map_err(|e| Status::internal(format!("join: {e}")))?
        .map_err(|e| status_from(&e))?;
        // A renewed RUN lease is a heartbeat — refresh the hub's
        // routing snapshot so the watchdog tick only probes claims
        // whose snapshot also expired. The DB lease stays the single
        // truth; this hook is a pure optimization. (Only a successful
        // renew reaches this line; a stale busy entry is a harmless
        // no-op refresh.)
        if renew_is_run_lease {
            let expires = lease.expires_at;
            self.state.hub.refresh_running(&renew_worker, expires);
        }
        Ok(Response::new(lease_reply(lease)))
    }

    async fn release_lease(
        &self,
        request: Request<ReleaseRequest>,
    ) -> Result<Response<Empty>, Status> {
        let req = request.into_inner();
        let pg = self.state.pg.clone();
        tokio::task::spawn_blocking(move || {
            ClusterStore::release_lease(&pg, &req.resource, &req.worker_id, req.fence)
        })
        .await
        .map_err(|e| Status::internal(format!("join: {e}")))?
        .map_err(|e| status_from(&e))?;
        Ok(Response::new(Empty {}))
    }

    async fn guard_fence(
        &self,
        request: Request<ReleaseRequest>,
    ) -> Result<Response<FenceReply>, Status> {
        let req = request.into_inner();
        let pg = self.state.pg.clone();
        let valid = tokio::task::spawn_blocking(move || {
            ClusterStore::guard_fence(&pg, &req.resource, req.fence)
        })
        .await
        .map_err(|e| Status::internal(format!("join: {e}")))?
        .map_err(|e| status_from(&e))?;
        Ok(Response::new(FenceReply { valid }))
    }

    async fn drain(&self, request: Request<DrainRequest>) -> Result<Response<DrainReply>, Status> {
        let req = request.into_inner();
        let pg = self.state.pg.clone();
        let worker_id = req.worker_id;
        let status = tokio::task::spawn_blocking(move || ClusterStore::drain(&pg, &worker_id))
            .await
            .map_err(|e| Status::internal(format!("join: {e}")))?
            .map_err(|e| status_from(&e))?;
        Ok(Response::new(DrainReply { status }))
    }

    async fn drain_complete(
        &self,
        request: Request<DrainRequest>,
    ) -> Result<Response<Empty>, Status> {
        let req = request.into_inner();
        let pg = self.state.pg.clone();
        let worker_id = req.worker_id;
        tokio::task::spawn_blocking(move || ClusterStore::complete_drain(&pg, &worker_id))
            .await
            .map_err(|e| Status::internal(format!("join: {e}")))?
            .map_err(|e| status_from(&e))?;
        Ok(Response::new(Empty {}))
    }

    type WatchDispatchesStream = ReceiverStream<Result<pb::DispatchAssignment, Status>>;

    /// Subscribe a worker to dispatch assignments (ADR-049 §1). The
    /// worker must EXIST (mTLS authenticates the channel; this checks
    /// enrollment). An unknown worker is refused; a draining/drained
    /// worker may subscribe but `claim_next_run` will never serve it.
    async fn watch_dispatches(
        &self,
        request: Request<WatchRequest>,
    ) -> Result<Response<Self::WatchDispatchesStream>, Status> {
        let worker_id = request.into_inner().worker_id;
        if worker_id.is_empty() {
            return Err(Status::invalid_argument("worker_id is required"));
        }
        let pg = self.state.pg.clone();
        let id_for_check = worker_id.clone();
        let known =
            tokio::task::spawn_blocking(move || ClusterStore::get_worker(&pg, &id_for_check))
                .await
                .map_err(|e| Status::internal(format!("join: {e}")))?
                .map_err(|e| status_from(&e))?;
        if known.is_none() {
            return Err(Status::not_found("unknown worker — enroll first"));
        }
        let rx = self.state.hub.subscribe(&worker_id);
        Ok(Response::new(ReceiverStream::new(rx)))
    }

    /// A fence-quoted dispatch report (ADR-049 §4). The lease gate in
    /// `apply_dispatch_result` is the ONLY truth: a stale/forged fence
    /// is `aborted` and the run row is untouched. `running` keeps the
    /// claim long-lived; terminal outcomes settle the busy entry.
    async fn report_dispatch(
        &self,
        request: Request<ReportRequest>,
    ) -> Result<Response<Empty>, Status> {
        let req = request.into_inner();
        if req.run_id.is_empty() || req.worker_id.is_empty() {
            return Err(Status::invalid_argument(
                "run_id and worker_id are required",
            ));
        }
        if !matches!(req.outcome.as_str(), "running" | "completed" | "failed") {
            return Err(Status::invalid_argument(
                "outcome must be running | completed | failed",
            ));
        }
        let pg = self.state.pg.clone();
        let worker_for_store = req.worker_id.clone();
        let status = tokio::task::spawn_blocking(move || {
            ClusterStore::apply_dispatch_result(
                &pg,
                &req.run_id,
                &worker_for_store,
                req.fence,
                &req.outcome,
            )
        })
        .await
        .map_err(|e| Status::internal(format!("join: {e}")))?
        .map_err(|e| status_from(&e))?;
        if status == "running" {
            self.state.hub.mark_running(&req.worker_id);
        } else {
            self.state.hub.settle_busy(&req.worker_id);
        }
        Ok(Response::new(Empty {}))
    }
}

/// Serve the coordinator on an ALREADY-BOUND listener with REQUIRED
/// mTLS. No TLS=off mode exists (ADR-042 §2). Binding in the caller
/// keeps the bound address observable for tests (port 0).
pub async fn serve_bound(
    listener: tokio::net::TcpListener,
    state: CoordinatorState,
    identity: ServerIdentity,
) -> Result<tokio::task::JoinHandle<()>, Status> {
    tls::init_crypto();
    let svc =
        pb::cluster_coordinator_server::ClusterCoordinatorServer::new(ClusterCoordinatorSvc {
            state,
        });
    let tls = tonic::transport::ServerTlsConfig::new()
        .identity(identity.identity)
        .client_ca_root(identity.client_ca_root);
    let server = Server::builder()
        .tls_config(tls)
        .map_err(|e| Status::internal(format!("tls config: {e}")))?
        .add_service(svc)
        .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener));
    Ok(tokio::spawn(async move {
        if let Err(e) = server.await {
            eprintln!("cluster coordinator server error: {e}");
        }
    }))
}

/// Dial a coordinator over mTLS as an enrolled worker. `endpoint` is
/// a static URI ("https://localhost:PORT"); its host must match the
/// server certificate's SAN (tests use "localhost").
pub async fn connect(
    endpoint: &'static str,
    identity: ClientIdentity,
) -> Result<
    pb::cluster_coordinator_client::ClusterCoordinatorClient<tonic::transport::Channel>,
    Status,
> {
    tls::init_crypto();
    let tls = tonic::transport::ClientTlsConfig::new()
        .identity(identity.identity)
        .ca_certificate(identity.ca_certificate)
        .domain_name(identity.domain_name);
    let channel = tonic::transport::Channel::from_static(endpoint)
        .tls_config(tls)
        .map_err(|e| Status::internal(format!("client tls: {e}")))?
        .connect()
        .await
        .map_err(|e| Status::internal(format!("connect {endpoint}: {e}")))?;
    Ok(pb::cluster_coordinator_client::ClusterCoordinatorClient::new(channel))
}
