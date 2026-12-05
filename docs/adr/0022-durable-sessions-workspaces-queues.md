# ADR-022: Durable Sessions, Workspaces and Session Message Queues (M2-01)

**Status:** Accepted · **Date:** 2026-12-05 · **Milestone:** M2-01
**Supersedes:** none · **Complements:** ADR-021 (M1 gate), ADR-020 (local Web Control Plane)

## Context

Milestone 2 moves LBAP from "runs are the only durable entity" to the Cloud V4
surface area. Three domain objects were missing:

1. **Sessions** — runs carried `session_id` as a bare string and
   `profile_sessions` linked profiles to opaque session ids; there was no
   session entity to own status, a workspace, or a queue.
2. **Workspaces** — the TODO names "pre-run staging, uploads, downloads,
   provenance, quotas" with no durable home.
3. **Session message queues** — humans need to feed text (and steering,
   interrupts, confirmations) into a RUNNING agent safely.

The Cloud V4 wire shapes (`docs/reference/browser-use-cloud-v4.openapi.json`)
are the compatibility target for M2-02, so the domain layer mirrors them
today: `QueuedMessage` (modes `queue|steer|interrupt|confirmed`, statuses
`pending|dispatching|consumed|cancelled|superseded|failed`, integer ids),
`WorkspaceInfo` (id/name/archived/timestamps), `WorkspaceFileInfo`
(path/size/lastModified), `WorkspaceSizeInfo` (usedBytes/maxBytes),
`SessionInfo.status` (`queued|dispatching|running|completed|failed|cancelled`).

## Decision

### 1. Sessions are the durable anchor; their status graph is V4-identical

`sessions` table: `id, project_id, status, workspace_id (NULL FK),
created_at, updated_at`. `core_domain::SessionState` reproduces the V4 enum
exactly — the v4 layer (M2-02) serializes with **zero translation**. The
legal graph: `queued → dispatching → running → completed|failed|cancelled`,
with `queued → cancelled` and `dispatching → failed|cancelled` escapes.
Human handoff stays a RUN-level state (`RunState::AwaitingHuman`); pausing a
session for takeover is expressed through leases, not a session status —
this keeps `SessionState` wire-compatible with V4 forever.

### 2. Workspaces exist before their session (pre-run staging)

`workspaces.session_id` is **nullable on purpose**: a human stages files into
a workspace BEFORE the run/session exists, and the session binds the
workspace later via `SessionStore::bind_workspace` (one-time set; rebinding
to a different workspace is a conflict). The registry stores metadata only
(path, size, content type, sha256, provenance); physical bytes live under
the workspace directory the API layer provisions (wired in M2-02). Every
file row carries `FileProvenance` (`upload | staging | download`) —
provenance is a query, never a reconstruction. Unsafe paths (absolute,
`..` segments, empty) are rejected at the storage boundary.

### 3. Quotas are enforced at write time, replacement-aware

`workspaces.max_bytes` (default 1 GiB) bounds `SUM(size)`. `add_file` runs
the quota check and the upsert inside one connection closure: a re-upload at
the same path REPLACES the row, so the freed bytes count back before the new
size is charged. Over-quota writes raise `StorageError::QuotaExceeded`
with full accounting (`used + requested > max`).

### 4. The queue is pull-only, cancel-before-claim, boundary-delivered

`session_messages`: integer ids (V4 parity), `position` for delivery order,
`mode`, `status`, `needs_confirmation`.

- **append** positions last; a new `interrupt` **supersedes older pending
  interrupts** (only the newest interrupt matters).
- **reorder** must be an exact permutation of the session's PENDING ids —
  a stale reorder (missing id, duplicate, foreign id) is a conflict, never a
  silent no-op; positions renumber after the highest non-pending position so
  consumed history never interleaves with the new batch.
- **cancel** is legal only `pending → cancelled`. Once claimed
  (`dispatching`) the message is committed to the agent turn — the cancel
  window has closed. This is enforced by the `MessageStatus` transition
  table, so the API layer cannot express it wrongly.
- **claim_next** is the ONLY delivery path, called by the runner at safe
  turn boundaries (between steps / task edges). Priority:
  `interrupt → steer → queue → confirmed`; within one mode, lowest position
  wins. Claim sets `dispatching` + `dispatched_at`; the turn ends with
  `consume` (or `fail`) stamping `finished_at`.
- **confirmation gate**: `needs_confirmation` messages are invisible to
  `claim_next` until `confirm` clears the flag.
- Nothing is ever pushed mid-step: "safe turn boundary delivery" is a
  property of the store's API surface, not a convention.

### 5. FK discipline

`session_messages.session_id → sessions(id)` and
`workspace_files.workspace_id → workspaces(id) ON DELETE CASCADE`;
`sessions.workspace_id → workspaces(id)` (nullable). Queuing to an unknown
session is refused with a clear invariant error, and `ProfileStore::create_with_id`
(ADR-021) remains the pattern for supervisor-known ids.

## Consequences

- M2-02 maps V4 routes 1:1 onto these stores with no status translation.
- The physical file IO (upload multipart, staged-dir provisioning, browser
  download fan-in, `url` links in `WorkspaceFileInfo`) is deliberately out
  of scope here — the storage layer stays pure registry; M2-02 wires IO and
  keeps metadata authoritative.
- Interrupt semantics (pause + inject) are the runner's concern; the store
  only guarantees the newest interrupt survives and outranks everything at
  claim time.
- Tests: 16 new storage tests + 5 core-domain tests cover the graphs,
  reorder permutation rules, cancel-before-claim, the confirmation gate,
  replacement-aware quotas, provenance, path safety and cascades.

## References

- `docs/reference/browser-use-cloud-v4.openapi.json` (wire shapes)
- PSD §4 (durable state, event-sourced runs) — sessions join the same
  durability regime (WAL + synchronous=FULL + secure_delete)
- ADR-021 (page-direct CDP; `create_with_id` seam)
