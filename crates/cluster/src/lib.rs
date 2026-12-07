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

pub mod tls;

pub use tls::{client_identity, server_identity, ClientIdentity, IdentityPem, ServerIdentity};

use std::sync::Arc;
use tonic::transport::Server;
use tonic::{Request, Response, Status};

use pb::cluster_coordinator_server::ClusterCoordinator;
use pb::{
    DrainReply, DrainRequest, Empty, EnrollReply, EnrollRequest, FenceReply, FenceRequest,
    HeartbeatReply, HeartbeatRequest, LeaseReply, LeaseRequest, ReleaseRequest,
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
        let pg = self.state.pg.clone();
        let lease = tokio::task::spawn_blocking(move || {
            ClusterStore::renew_lease(&pg, &req.resource, &req.worker_id, req.fence, req.ttl_ms)
        })
        .await
        .map_err(|e| Status::internal(format!("join: {e}")))?
        .map_err(|e| status_from(&e))?;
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
