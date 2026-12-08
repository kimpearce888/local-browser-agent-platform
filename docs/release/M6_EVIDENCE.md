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
  LBAP_TEST_PG_URL exported) -> all passed, 0 failed (495 passed +
  1 ignored after ADR-053 — the 495 baseline + the new watchdog leg;
  the throughput bench moved to the explicit release-gate run).
- `python && uv run --frozen pytest` -> 110 passed; ruff -> clean;
  `scripts/agent_status.py --strict` -> PASSED.
- UI four-line gate (PSD §5 gate 3): lint/typecheck clean, vitest
  18-0, vite build ok.

## M6-02 — Throughput benches run only on an idle machine (ADR-053)

The M6-01 push failed the CI `Rust Build, Clippy & Tests` job on the
hot-path bench: 36-37k ops/s < the 50k debug floor on a SHARED
runner — the exact sensitivity ADR-051 recorded without
formalizing. Fix:

- `m4_06_bench` is `#[ignore]`d: `cargo test --workspace` (PSD §5
  gate 1) is now deterministic everywhere. Verified: default run
  reports `1 ignored`.
- `packaging/release_gate.py` gains step 6 and runs the bench
  EXPLICITLY (`-- --ignored --nocapture`) on the operator's idle
  machine. Verified at this commit: `BENCH action_digest ... 73646
  ops/sec` (> 50k debug floor), `BENCH gate_checkout ... 319679
  ops/sec` (> floor), `test result: ok. 1 passed` — RELEASE GATE:
  ALL STEPS PASSED (6 steps).
- The regression guard keeps its teeth; nothing about the floors
  changed — only where the measurement is valid.

## M6-03 — Serial env lock for approval-policy tests (ADR-054)

The second CI failure: `grant_consume_flow_is_digest_bound_and_
single_use` saw `decision: "auto"` for an over-threshold payment —
`policy_of()` reads PROCESS-GLOBAL env vars and the env-widening
test's `set_var(1000000)` window raced a parallel test's read.
Fix: module-level `tokio::sync::Mutex` (ENV_SERIAL); the widening
test holds it across set->assert->remove, the default-posture test
holds it for its whole body. Product behavior unchanged.

Verified at this commit: `cargo test -p api-server --lib` -> 33/0
THREE consecutive runs (the race window made the failure rare, so
the repeated clean runs are the regression evidence); clippy 0,
fmt clean. RELEASE GATE: ALL 6 STEPS PASSED (rerun after ADR-053).

## M6-04 — Wire-level e2e for the legacy 2025-11-25 MCP era (ADR-055)

PSD §3.5's Dual-Era requirement had wire proof only for the
2026-07-28 era; the legacy era (rmcp `legacy_session_mode`) had
unit tests only. A native-HTTP test now behaves exactly like a real
2025-11-25 client against the SAME real server binary:

- `initialize` with `protocolVersion` in the BODY -> `Mcp-Session-Id`
  issued + legacy version echoed;
- `notifications/initialized` + `tools/list` under the session ->
  the REAL registry (contains `lbap_create_run`);
- `tools/call lbap_create_run` under the session -> the run is
  REALLY created (`structuredContent.status == "queued"`);
- the same call WITHOUT the session header is refused (non-200);
- body parsing tolerates JSON and SSE framing (the contract is the
  JSON-RPC content).

Verified at this commit: `cargo test -p mcp-cli --test mcp_e2e` ->
**10 passed, 0 failed** (the stateless-era tests in the same binary
double as the coexistence regression: one server, two eras, both
green).

## M6-05 — HAR 1.2 Network Collector (ADR-056)

PSD §3.3 fan-out #3 ("HAR 1.2 Network Collector (redacts
Authorization, Cookie, Set-Cookie, Proxy-Authorization, and secret
canary values before persistence)") — paid the ADR-0036 §7 deferral
("when those surfaces land they MUST route through
storage::redaction::scrub") and the M3-03 TODO note.

- `browser-runtime::har::HarCollector` consumes the EXISTING gateway
  event broadcast (`Network.requestWillBeSent` /
  `responseReceived` / `loadingFailed`); entries keyed by requestId;
  an UNMATCHED failure becomes a standalone failed entry (forensics,
  never silently dropped).
- Redaction BEFORE serialization: the four credential header classes
  (both directions, case-insensitive) become `[REDACTED]` with the
  NAME kept; HAR cookies arrays export `[]`; surviving header
  values, the URL and every query-string value route through
  `storage::redaction::scrub` (canaries -> `[REDACTED:lbap-canary]`;
  no redactor installed = honest no-op).
- HAR 1.2 envelope (log.version 1.2, creator, required
  request/response/cache/timings fields; sizes -1 = unknown, never
  invented); `write_to` = tmp + rename atomic.
- Honest scope note: per-session collector ownership (start/stop at
  the supervisor layer + artifact-ledger registration) is NOT in
  this atomic task; the collector is ready to be owned by whatever
  session lifecycle lands it.
- Also fixed: `storage::redaction` now re-exports `CanaryRedactor`
  (its `install`/`redactor` signatures already expose the type —
  callers needed the name without a vault dependency).

Tests (12): 11 unit (credential headers lose values both directions
with no credential substring in the document; canary scrub across
URL/query/header; cookies arrays empty; loadingFailed status-0 with
error text; standalone failure entry; unmatched request kept;
monotonic timestamp wait diff; wallTime -> RFC 3339 incl. leap-day;
unknown methods ignored; atomic write round-trip; HAR 1.2 required
fields) + 1 REAL gateway-broadcast e2e (mock socket emits the three
Network frames on the wire; collector collapses request+response
into one entry, standalone failure entry, 201 status, 400 ms wait,
credential/canary substrings absent from the whole document).
Gates: fmt clean / clippy 0 / RUST workspace green (PG-backed) /
pytest 110-0 / ruff / strict PASS / UI 18-0 + lint + typecheck +
build.
