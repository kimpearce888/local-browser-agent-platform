# ADR-041: M4-01 Storage & Artifact Backends — PostgreSQL Adapter + S3/MinIO Artifact Store

- **Status:** Accepted (2026-12-07)
- **Task:** M4-01 — "Implement PostgreSQL storage adapter + S3/MinIO-compatible artifact store while keeping SQLite single-node zero-dependency desktop mode clean."
- **Supersedes:** none. **Extends:** ADR-011 (storage engine), ADR-012 (runs/artifact FS store), PSD §"Persistence: SQLite WAL (M1–M3 zero-config desktop/single-node); PostgreSQL + S3/MinIO adapter (M4 cluster)".

## Context

M1–M3 run entirely on `rusqlite` (bundled SQLite WAL) + an XDG filesystem artifact store. The M4 milestone introduces self-hosted CLUSTER mode (M4-02: remote workers, multi-user), which needs (a) a shared durable database and (b) a shared artifact store. The specs deliberately do NOT name client libraries — the choice is ours, with two hard constraints:

1. **Desktop mode must stay clean** — zero-config SQLite remains the default; no new dependencies may leak into the `storage` crate or the desktop startup path.
2. **Real tests, real servers** — an adapter that has only ever been type-checked is not evidence (repo rule since M0).

## Decision

### 1. Two NEW crates, zero changes to `storage`'s dependency set

- `crates/storage-pg` — PostgreSQL adapter for the **durable core** (`runs`, `run_events`, `schema_migrations`), with the SAME public shapes (`RunRow`, `EventEnvelope`, `Created<T>`, `StorageError`) and the SAME semantics as the SQLite stores: `core_domain` state graph enforced in-process before UPDATE, `INSERT … ON CONFLICT DO NOTHING` idempotent create-or-get, result setters as independent column writes, ZDR purge (delete row + events, then `VACUUM ANALYZE`), and — critically — the **canary redaction scrub applied before any payload becomes durable**, reusing `storage::redaction::scrub` so the M3 guarantee ("a leaked secret never reaches the database") holds byte-for-byte on PG.
- `crates/artifacts-s3` — an S3/MinIO-compatible artifact store: a **hand-rolled SigV4 client over `reqwest` (blocking, rustls)** using the workspace's existing `sha2` + `hmac` (+ `hex`). Operations mirror `ArtifactStore`'s contract: `put_bytes` (with sha256 recorded in `x-amz-meta-sha256`), `get_bytes` (sha256 verified on read), `head`, `delete`, `list` (ListObjectsV2 with prefix + max-keys). No aws-sdk (dep weight, desktop-clean rule), no vendored protocol code.

### 2. Sync facade over `tokio-postgres`

The workflow engine, team tick, and API handlers call storage synchronously (shared `&Db` pattern). Rewriting call sites to async would be an M4-02-sized refactor, so `storage-pg` wraps one `tokio-postgres::Client` behind a `Mutex` inside a private single-thread runtime and exposes **synchronous methods** with identical signatures to the SQLite stores. Rationale: cluster-mode concurrency arrives with M4-02's coordinator, which can shard per-agent clients; a pooled async surface is deferred until a real caller needs it (documented honestly, not silently).

### 3. Real-server test strategy

- **PostgreSQL:** `scripts/dev_pg.py` boots a REAL embedded PostgreSQL 16 via the `pgserver` PyPI wheel (no root, no container runtime needed in this sandbox) and exports `LBAP_TEST_PG_URL`; `storage-pg`'s integration test connects to it and runs the full parity suite. Without `LBAP_TEST_PG_URL` the test prints an honest `SKIPPED (no LBAP_TEST_PG_URL)` and passes — CI runs it for real (ubuntu-latest has PostgreSQL preinstalled; a CI step starts it and exports the URL).
- **S3:** `scripts/dev_s3.py` downloads SeaweedFS 3.96 (real production S3-compatible server, pinned release URL) and serves a genuine S3 API on loopback (`-master -s3 -dir … -ip …` flags); the artifact test creates a bucket over the S3 wire, roundtrips bytes, verifies sha256 metadata, lists, deletes. Skipped honestly when the server is unavailable. SeaweedFS is the test server; MinIO remains the documented deployment target — both speak the same S3 REST surface our client implements.

### 4. Parity scope (honest boundary)

M4-01 delivers **runs + run_events + schema_migrations** parity plus the S3 artifact contract. Profiles, workflows, approvals, teams tables keep SQLite/FS storage in M4-01 and gain PG adapters when M4-02's coordinator actually reads them — an adapter nobody calls is untested code by construction. The evidence doc lists exactly which tables are in scope.

## Consequences

- Desktop path untouched: `storage` deps unchanged; `storage-pg`/`artifacts-s3` are workspace members but no desktop binary depends on them (M4-02 wires the coordinator to opt in).
- SigV4 is ~120 lines over `sha2`/`hmac`/`reqwest` — small enough to own, fully covered against a real server (canonical request, presigned headers, `x-amz-content-sha256`, region stub `us-east-1`).
- `tokio-postgres` joins the workspace baseline (ADR-010 family) pinned to the version verified live on crates.io at implementation time.
- `hex` joins the workspace dev+regular deps (SigV4 digest encoding).
- CI gains a `storage-backends` job: starts PostgreSQL, runs `storage-pg` parity + `artifacts-s3` SeaweedFS suite, keeps the other four jobs unchanged.
