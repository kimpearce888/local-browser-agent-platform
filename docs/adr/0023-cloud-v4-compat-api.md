# ADR-023: Cloud V4 Compatibility API on Shared Domain Stores (M2-02)

**Status:** Accepted · **Date:** 2026-12-05 · **Milestone:** M2-02
**Complements:** ADR-022 (durable sessions/workspaces/queues), ADR-020 (local Web Control Plane)

## Context

The TODO requires a Cloud V4 Compatibility API (`/api/v4`) "backed by the
same domain services as `/api/v1`, generated/verified route-by-route
against `docs/reference/browser-use-cloud-v4.openapi.json`". The vendored
document declares **36 paths / 58 operations** across nine groups (runs,
sessions incl. queue/compact/budget/share, workspaces, browsers, profiles,
network-policies, extensions, integrations, stripe-link). Some groups map
onto stores that already exist; others (share, proxy providers, extension
review, provider OAuth) belong to later milestones.

## Decision

### 1. One router, one state, no parallel truth

`/api/v4` is a second router mounted by `queries::build_router` over the
SAME `Arc<ControlPlaneState>` (the control-plane `Db` + config). Every v4
handler calls the identical stores the `/api/v1` read model reads — the v4
facade is a protocol adapter, never a second implementation.

### 2. Wire fidelity is verified by walking the vendored document

`crates/api-server/tests/v4_compat.rs` loads the vendored OpenAPI at test
time and enforces three things:

1. **Surface equality** — the set of mounted (METHOD, path) pairs equals
   the document's declared operation set, minus exactly two documented
   LBAP-local extensions: `GET /api/v4/workspaces/{id}/files/download`
   (the byte sink for `WorkspaceFileInfo.url`) and `POST /api/v4/feedback`
   (the local feedback sink named by the TODO).
2. **Functional round-trips** — every group is driven end-to-end against
   the durable stores (create → read → mutate → delete, idempotency key
   replay, quota enforcement, cancel-before-claim, interrupt supersede,
   SHA-256 pinning).
3. **Schema validation** — responses are checked against the document's
   schemas: required fields, types, enums, nested `$ref`s (recursive
   validator in the test). The validator caught four real mismatches
   during development (run-status enum, BrowserSessionStatus's two-state
   view, NetworkPolicyDomainList wrapper objects, IntegrationResponse's
   full field list) — each was fixed in the FACADE, never by relaxing the
   test.

### 3. Status enums map, they are not renamed

- **Runs**: LBAP's PSD graph has states the v4 enum lacks
  (`created`, `validating`, `provisioning`). `v4_run_status()` folds
  `created|validating` → `queued` and `provisioning` → `dispatching`;
  everything else is identity. The durable store keeps the PSD truth.
- **Browsers**: v4 `BrowserSessionStatus` is a two-state VIEW
  (`active|stopped`) over the session graph: non-terminal → `active`,
  terminal → `stopped`. Browser sessions ARE durable sessions with
  browser metadata (`allowResizing`, `pdfRendererEnabled`, screen size,
  extension ids…) — one durable truth, no browser table fork.
  `DELETE /browsers/{id}` is deliberately absent: v4 deletes browser
  sessions through `/sessions/{id}`.

### 4. Physical workspace IO lands here, quota-aware

Uploads are real multipart writes into
`<data_root>/workspaces/{workspace_id}/` with SHA-256 digests recorded per
file (provenance = `upload`); quota checks run inside the store's
replacement-aware closure, and a quota failure removes the orphan bytes so
the staged directory never lies. Downloads stream the exact bytes back.
Workspace delete removes the registry row AND the directory. Extensions
upload via the same pattern into `<data_root>/extensions/{id}.zip` with the
SHA-256 pin recorded (M2-05's pinning primitive), manifest.json parsed with
the zip crate for name/version.

### 5. Honesty boundaries (501 with a pointer, never fake data)

Routes whose features belong to later milestones answer `501 Not
Implemented` with `plannedMilestone` in the body: share (M2-07), browser
proxy updates (M2-06). Local-truth routes report real state: integrations
list a catalog of providers, all `is_connected: false` (nothing can be
connected in local-only mode); `authorize` is 501 (OAuth needs an outbound
identity); `disconnect` on a disconnected provider is 409; stripe-link is
`isConnected: false`. Compact writes `compactRequested: true` into the
session's durable metadata — the request is real; the compaction itself
arrives with the agent loop (M3). Session cost aggregates run usage JSON
(LLM cost real; search/browser/proxy cost honestly `0.00` until their
subsystems ship in M2-04/M2-06).

### 6. Run create is idempotent and session-forming

`POST /runs` creates (or reuses by idempotency key) a run; without an
explicit `sessionId` it forms a session + workspace; `latestRunId` on the
session advances. Token/cost totals are derived from durable usage JSON —
zero until a worker reports, never fabricated.

## Consequences

- M2-03 can point the real `browser-use-sdk` at `http://127.0.0.1:<port>/api/v4`
  and exercise the same surface these tests drive.
- The two LBAP-local extensions are the ONLY additions beyond the vendored
  surface; the surface-equality test fails if anyone adds routes silently.
- M2-05 flips extensions from "registered + pinned" to "reviewed +
  enable/disable per profile" by filling in the `enabled` machinery;
  M2-06 fills the proxy modes; M2-07 fills share. Each removal of a 501
  must extend the schema-validated functional test in the same commit.
- `ServerMeta.milestone` is now `M2`; the `/api/v1/meta` test pins it.

## References

- `docs/reference/browser-use-cloud-v4.openapi.json` (wire truth)
- PSD §3.3 (Web Control Plane), §4 (durable state)
- ADR-022 (the stores this facade rides on)
