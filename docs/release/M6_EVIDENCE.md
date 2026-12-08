# M6 Evidence — Post-M5 Hardening

## M6-01 — Run-level watchdog for dead `running` workers (ADR-052)

Pays the follow-up explicitly recorded in ADR-049 §3: "a worker that
reported `running` and then died leaves its run in `running` — mid-run
liveness/recovery ... needs a run-level watchdog and is recorded as
follow-up".

Design (ADR-052):
- **DB lease = the single liveness truth.** No new RPC, no proto
  change: an alive worker heartbeats with the EXISTING generic
  `RenewLease(resource="run:<id>", fence, ttl_ms)` wire call. Renewal
  keeps the fence, so claim-time-quoted reports stay valid.
- `ClusterStore::reclaim_expired_running` — ONE tx: lease still owned
  by (worker, fence) and unreleased; unexpired -> `Ok(false)` (stand
  down); expired -> `running -> interrupted` (PSD §4 legal
  transition), `is_done` set, lease DELETED in the same tx,
  `Ok(true)`; missing/moved lease -> `StaleFence` (never a silent
  rewrite). `interrupted` is terminal — nothing is blindly requeued.
- `DispatchHub::tick` third branch: expired `running_reported` claims
  go through the reclaim; `Ok(true)` settles + counts, `Ok(false)`
  keeps the claim (worker alive), `StaleFence` settles, other errors
  retry next tick (never a silent drop). `tick()` now returns
  `(requeued, recovered, dispatched)`.
- The `RenewLease` RPC refreshes the hub's busy snapshot for
  `run:` resources — a pure routing optimization; the DB check stays
  authoritative.

### Tests — REAL PG + REAL mTLS (`crates/cluster/tests/dispatch_e2e.rs`)

`running_watchdog_heartbeat_survives_death_is_interrupted` (1/0):
1. claim -> report `running` (real wire, real coordinator);
2. ALIVE leg: ONE heartbeat renew via the generic wire call, then
   700 ms and several watchdog ticks later the run is STILL
   `running` (renewal keeps the fence — asserted);
3. DEAD leg: heartbeats stop -> the lease expires -> the watchdog
   interrupts the run (`interrupted`, PSD §4);
4. the `cluster_leases` row for `run:<id>` is GONE (COUNT == 0 —
   the delete happened in the reclaim tx);
5. the DEAD worker's old-fence terminal report is `Aborted` and the
   run STAYS `interrupted` (terminal absorbs nothing).

Full `cargo test -p cluster` -> 8/0 (dispatch_e2e 6/0 incl. the new
leg + mtls_e2e 2/0): the ADR-049 provisioning-requeue legs are
unregressed.

### Gates at this commit

- `cargo fmt --all -- --check` -> clean; `cargo clippy --workspace
  --all-targets -- -D warnings` -> 0 errors.
- `cargo test --workspace` (real PG via scripts/dev_pg.py,
  LBAP_TEST_PG_URL exported) -> all passed, 0 failed (496 total —
  the 495 baseline + the new watchdog leg).
- `python && uv run --frozen pytest` -> 110 passed; ruff -> clean;
  `scripts/agent_status.py --strict` -> PASSED.
- UI four-line gate (PSD §5 gate 3): lint/typecheck clean, vitest
  18-0, vite build ok.
