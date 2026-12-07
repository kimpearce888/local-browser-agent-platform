# ADR-042: M4-02 Cluster Coordinator & Remote Workers — gRPC/mTLS Stack, Enroll/Heartbeat/Lease with Fencing Tokens

- **Status:** Accepted (2026-12-07)
- **Task:** M4-02 — "Implement Self-Hosted Cluster Coordinator & Remote Linux Workers (mTLS gRPC transport, enrollment tokens, heartbeat/capability reporting, PostgreSQL fencing-token leases, worker drain, safe crash recovery without duplicate side effects)."
- **Extends:** ADR-041 (storage-pg is the coordinator's database; artifacts-s3 the shared store), PSD §2 (cluster: Session & Run Supervisor, worker IPC), PSD §4.

## Context

M1–M3 run single-node: one process, SQLite, local FS. M4 introduces a self-hosted CLUSTER: several Linux workers (each running the browser stack) coordinated by one coordinator service with a shared PostgreSQL control plane. The coordinator must hand out browser-session LEASES so a session/run touches exactly one worker even across crashes — that is where fencing tokens come in. The PSD names the mechanisms (mTLS gRPC, enrollment tokens, heartbeat, fencing-token leases, drain, crash recovery) but not the libraries or schema; those are ours to choose with real-test evidence.

## Decision

### 1. gRPC stack: `tonic` 0.14.9 (pinned, ADR-010 family), codegen via `tonic-build` with vendored `protoc`

- tonic 0.14.9 / tonic-build 0.14.9 / prost 0.14.6 — all verified live on crates.io 2026-12-07. Hand-rolling gRPC would mean owning HTTP/2 framing (h2 + manual HPACK + gRPC length-prefixed messages + deadlines) — pure risk with zero benefit; tonic is the standard and testable.
- `prost-build` requires a `protoc` binary. Neither the dev sandbox nor a policy-clean CI container may depend on system packages, so `protoc-bin-vendored` 3.3.0 is a BUILD-time dependency of the `cluster` crate: build.rs sets `PROTOC` to the vendored binary. Same path in the sandbox and on CI — no "works only in CI" split.
- New crate `crates/cluster` holds the proto, the tonic service, the mTLS bootstrap, and the client — `api-server` stays gRPC-free until M4-05 wiring. Nothing desktop-path touches it.

### 2. mTLS: `rustls` 0.23.48 + `tokio-rustls` 0.26.6, identities minted by `rcgen` 0.14.11 in tests

- The coordinator requires a CLIENT certificate (mutual TLS); the worker presents its enrolled identity. No TLS=off mode exists: the service refuses to bind without a server cert, and the client refuses to connect without CA+cert+key. Enrollment tokens bootstrap trust ONCE per worker (out-of-band); the coordinator mints the worker's client cert from its own CA at enrollment time, and the returned cert IS the worker identity thereafter.
- For real tests, `rcgen` generates a test CA + server cert (SAN `localhost`/`127.0.0.1`) + per-worker client certs IN THE TEST PROCESS — the loopback suite then speaks genuine mTLS with certificate verification, not a mock transport.

### 3. PostgreSQL fencing-token leases (storage-pg migration 003; the honest crash-safety core)

- `cluster_workers(id, name, capabilities, status, last_seen_at, drained_at, enrolled_at)` — enrollment via single-use `cluster_enrollment_tokens(token, expires_at, used_by)`.
- `cluster_leases(resource, owner, fence BIGINT, expires_at, released_at)` — one row per resource (PRIMARY KEY(resource)); `fence` comes from a dedicated PostgreSQL SEQUENCE (`cluster_fence_seq`), so it is strictly monotonic per database even across coordinator restarts.
- Acquire: single `INSERT ... ON CONFLICT (resource) DO UPDATE SET owner=..., fence=nextval('cluster_fence_seq'), expires_at=... WHERE cluster_leases.expires_at <= now() OR released_at IS NOT NULL OR cluster_leases.owner = $owner` — a lease is re-acquirable by the SAME owner (renew) or by ANYONE once expired/released. The returning fence is the token every side-effecting operation must quote.
- Guard (the "no duplicate side effects" guarantee): `guard_fence(resource, fence)` = `UPDATE cluster_leases SET fence=fence WHERE resource=$1 AND fence=$2 AND released_at IS NULL AND expires_at > now()` — row-affected==1 means "still valid holder". A crashed worker's renewed-by-someone-else lease yields affected==0, and the stale side effect is REFUSED, not executed twice.
- Release + Drain: release stamps `released_at` (row stays, fence preserved — history); drain flips worker status to `draining` (new leases refused) then `drained`, with a heartbeating worker periodically reporting drain completion. Worker liveness = `last_seen_at` heartbeat with TTL; a dead worker's leases are NOT silently revoked — they expire by TTL and the fence bump on re-acquire is what protects the cluster (crash-consistency by monotonicity, not by trust).

### 4. Honest scope boundary

- M4-02 delivers the transport + lease-plane: Enroll / Heartbeat / AcquireLease / RenewLease / ReleaseLease / Drain over mTLS, with the PG store semantics fully tested on REAL PostgreSQL and the mTLS path fully tested on REAL loopback TLS. Run DISPATCH (coordinator picks a worker and streams run events) lands with M4-02's follow-up inside the supervisor integration, where the M1 supervisor calls `AcquireLease` before any run starts — that wiring is M4-05-visible, not silently promised here.
- The coordinator runs as its own binary later (M4-05 packaging); in M4-02 it is a library service embeddable in any tokio process, tested in-process.

## Consequences

- New pinned deps (verified live 2026-12-07): tonic 0.14.9, tonic-build 0.14.9, prost 0.14.6, rustls 0.23.48, tokio-rustls 0.26.6, rcgen 0.14.11, protoc-bin-vendored 3.3.0 — all inside the NEW crate; storage-pg gains only its migration 003 (pure DDL).
- CI: `storage-backends` job already has PostgreSQL; the cluster tests need no new services (loopback mTLS). Vendored protoc makes build.rs portable everywhere.
- Crash semantics are monotonicity-based and provable: the e2e suite includes a stale-fence rejection test (holder A acquires fence N, lease re-acquired by B with fence N+1, A's guard_fence(N) is refused).
