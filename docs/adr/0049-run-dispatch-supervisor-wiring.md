# ADR-049: DEBT-03 Run-Dispatch Supervisor Wiring — WatchDispatches + Fence-Quoted Reporting over the Existing Lease Plane

- **Status:** Accepted (2026-12-08)
- **Task:** DEBT-03 (TODO "Post-v1.0 Recorded Deferrals"; deferred by ADR-042: "Run DISPATCH (coordinator picks a worker and streams run events) lands … inside the supervisor integration, where the M1 supervisor calls `AcquireLease` before any run starts").
- **Extends:** ADR-042 (mTLS lease plane), `storage_pg::cluster` (enroll/lease/fence/drain semantics), `storage_pg::runs` (graph-checked transitions), PSD §4 run state machine (`queued -> provisioning -> running -> completed|failed`).

## Context

The coordinator has transport (tonic gRPC over REQUIRED mTLS), leases
(monotonic per-resource fences), and drain — but nothing DISPATCHES
runs: a queued run sits in PostgreSQL forever, and a worker has no way
to learn about it. The gap is exactly ADR-042's recorded deferral.

## Decision

### 1. Dispatch is PULL-with-PUSH-delivery on the existing plane

No new trust domain, no new transport: dispatch rides the SAME mTLS
gRPC service and the SAME fence discipline.

- `WatchDispatches(WatchRequest{worker_id}) returns (stream DispatchAssignment)`:
  an enrolled worker subscribes; the supervisor pushes claims as they
  happen. Assignment = `{run_id, task, resource:"run:<id>", fence,
  expires_at_ms}` — the fence comes from the CLAIM, so every later
  effect the worker performs quotes it (ADR-042's crash rule).
- `ReportDispatch(ReportRequest{run_id, worker_id, fence, outcome})`:
  the worker's fence-quoted progress report. `outcome ∈ {running,
  completed, failed}`. The coordinator verifies the lease is STILL
  held by THIS worker with THAT fence before applying any transition;
  a stale/forged fence is `aborted` on the wire and the run row is
  untouched.

### 2. The claim is ONE transaction (crash-safety core)

`ClusterStore::claim_next_run(db, worker_id, ttl_ms)` — a single
transaction on the shared PG client:

1. `SELECT ... FROM runs WHERE run_status='queued' ORDER BY created_at
   LIMIT 1 FOR UPDATE SKIP LOCKED` — concurrent supervisors and
   multi-worker races are safe at the row level;
2. `UPDATE runs SET run_status='provisioning'` (graph-checked state);
3. INSERT a lease on `run:<id>` with the per-resource monotonic fence
   and the active-worker check REUSED from `acquire_lease`
   (draining/drained/unknown workers get nothing);
4. Return `{run, fence, expires_at}` — or `None` when the queue is
   empty.

Because the state flip and the lease commit atomically, a crash
between "picked" and "assigned" cannot double-dispatch: either both
happened (lease + fence exist, run is provisioning) or neither did
(run is still queued, fence was never minted).

### 3. The supervisor loop, honestly bounded

`cluster::dispatch::DispatchHub` (lives in `CoordinatorState`):
- registry of live subscribers (`worker_id -> mpsc sender`), filled by
  the `WatchDispatches` handler, drained on client disconnect;
- a BUSY set (`worker_id -> (run_id, fence, expires_at)`): a worker
  with an unanswered assignment is skipped — no double-push — until it
  reports or its claim expires;
- `run_dispatch_loop(interval)`: every tick, first reclaim expired
  BUSY claims (requeue: `provisioning -> queued`; SAFE by fences — the
  old worker's late report quotes the old fence and is rejected), then
  for each idle subscriber `claim_next_run` and push. The loop is
  spawned EXPLICITLY by the deployer with a configurable interval
  (tests: 30 ms) — the gRPC server does not secretly supervise.

**Known limit, recorded:** a worker that reported `running` and then
died leaves its run in `running` — mid-run liveness/recovery is not
this ADR's scope (it needs a run-level watchdog and is recorded as
follow-up); the provisioning phase, where every dispatch decision
lives, is fully covered.

### 4. Reporting applies the graph-checked transition

`ClusterStore::apply_dispatch_result(db, run_id, worker_id, fence,
outcome)`: verify lease (owner + fence) → apply `running` (from
provisioning) or `completed`/`failed` (from provisioning or running)
with the SAME allowed-transition rules as `RunStore::transition`; for
terminal outcomes the lease is deleted in the same transaction — the
resource is done, no zombie lease can fence-block a future re-run of
the same id.

### 5. Tests (REAL: real PostgreSQL 16 + real mTLS loopback)

`crates/cluster/tests/dispatch_e2e.rs`, reusing the ADR-042 harness
(rcgen CA + per-worker client identities + `serve_bound` on
127.0.0.1:0):

- enroll → subscribe → insert queued run → assignment arrives with
  run_id/fence; `GuardFence` confirms it is live;
- fence-quoted `running` then `completed` → run row reaches
  `completed`, lease gone;
- wrong-fence report → `aborted`, run row untouched;
- two workers, two queued runs → distinct assignments, no run handed
  to two workers;
- `drain` → no further assignments to that worker;
- expired claim (tiny TTL) → run auto-requeued, late stale-fence
  report rejected.

## Consequences

- ADR-042's sentence is now true: the supervisor picks a worker and
  streams run events; workers call `AcquireLease` semantics implicitly
  through the claim itself.
- The lease plane grew its first consumer — every future worker-side
  side effect (browser sessions, REPL plans) inherits the same fence
  discipline for free.
