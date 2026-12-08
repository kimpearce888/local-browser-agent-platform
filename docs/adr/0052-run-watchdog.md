# ADR-052: M6-01 — Run-Level Watchdog for Dead `running` Workers

- **Status:** Accepted (2026-12-08)
- **Task:** M6-01 — pays the follow-up ADR-049 §3 explicitly recorded:
  "a worker that reported `running` and then died leaves its run in
  `running` — mid-run liveness/recovery ... needs a run-level watchdog
  and is recorded as follow-up".
- **Extends:** ADR-049 (dispatch supervisor), PSD §4 state machine
  (`running -> interrupted` is a legal transition),
  `cluster_leases` fencing plane (ADR-042/049).

## Context

The dispatch plane mints a fence lease per claimed run. Terminal
reports delete it; the supervisor tick requeues expired
**provisioning** claims (fence-verified). But after a worker reports
`running`, its claim is deliberately exempt from requeue — and its
lease row is never re-examined. If the worker process dies mid-run the
run stays `running` forever and the lease blocks nothing useful.

## Decision

1. **The DB lease is the single liveness truth.** No new RPC, no new
   proto field: an alive worker heartbeats with the EXISTING generic
   `RenewLease(resource="run:<id>", fence, ttl_ms)` wire call
   (ADR-042 lease plane). `fence` is NOT bumped by renew — reports
   quoted from claim time stay valid.
2. **`reclaim_expired_running(db, run_id, worker_id, fence)
   -> Result<bool>`** — ONE transaction: the lease row must still be
   owned by (`worker_id`, `fence`) and unreleased. Lease unexpired →
   `Ok(false)` (alive; the watchdog stands down). Lease expired → the
   run row must be `running`, then the state machine applies
   `running -> interrupted` (PSD §4), `is_done` set, the lease is
   DELETED in the same transaction, and `Ok(true)` is returned. A
   missing/moved lease is `StaleFence` — never a silent rewrite.
   `interrupted` is terminal: nothing is blindly requeued; half-executed
   work reaches a human via the recovery flow, exactly as the PSD
   state machine intends.
3. **Hub tick gains the third branch.** Busy claims that expired AND
   reported `running` go through `reclaim_expired_running`:
   `Ok(true)` → claim settled, `recovered` count incremented;
   `Ok(false)` → the claim stays (worker alive); `StaleFence` → the
   lease moved on, the claim is settled. `tick()` now returns
   `(requeued, recovered, dispatched)`.
4. **Renew hook:** the generic `RenewLease` RPC refreshes the hub's
   in-memory busy entry when the resource is a `run:<id>` lease — a
   routing optimization so the tick only probes claims whose hub
   snapshot also expired. The DB check remains authoritative.

## Consequences

- ADR-049's known limit is paid: no run can silently rot in
  `running`. The provisioning watchdog (untouched) and the new
  running watchdog cover the whole dispatch lifecycle.
- Heartbeats are opt-in for workers, but NOT heartbeating now has a
  defined outcome (`interrupted`) instead of an undefined one.
- `RenewLease` gains one narrow responsibility for run resources;
  its generic behavior for other resources is unchanged.
