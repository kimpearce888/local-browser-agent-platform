# ADR-021: M1-11 Milestone Acceptance Gate — Real E2E Harness

- **Date:** 2026-12-05
- **Status:** Accepted
- **Milestone / Task:** M1-11
- **Decider:** Autonomous Agent

## Context

M1-11 is the Milestone 1 acceptance gate: one automated end-to-end test
(local fixture LLM + local Chromium) proving setup → qualify → run →
live viewer → human takeover → return → follow-up (`add_new_task()`) →
persistent profile survives restart → zero orphan processes → zero
outbound telemetry. Every component exists and is tested in isolation
(supervisor live smoke, CDP gateway + screencast multiplexer, viewer
lease/frames, worker `run_one_task`, `AgentRunner.add_new_task`
continuation, qualification CLI, telemetry hardening, storage CAS).
Three seams were never wired in production:

1. **Attach pump**: `ScreencastMultiplexer::subscribe_viewer()` →
   `ViewerState.frames` (viewer.rs calls this "M1-11 e2e proves it").
2. **Production drive path**: `SessionIpcServer::serve_one` +
   `StorageSessionHandler` over a real spawned worker subprocess
   (`uv run python -m host_worker.worker`) — until now only both sides'
   unit tests met in the middle.
3. **Follow-up delivery**: the IPC protocol is worker-initiated
   (`run.start` from worker). `add_new_task()` continuation fires only
   when the SAME `AgentRunner` executes a second turn — which no
   message can currently trigger: once a worker finishes `run.done`,
   the supervisor has no way to hand it the next task.

## Options Considered

1. **Second worker process for the follow-up leg.** Rejected: a fresh
   process builds a fresh `AgentRunner`, so browser-use's
   `add_new_task()` conversation continuation — the explicit TODO
   requirement — never executes. The gate would prove something else
   and label it as the requirement.
2. **Drive `AgentRunner` in-process from the harness.** Rejected: it
   bypasses the real IPC/worker subprocess boundary, so the gate would
   not prove the production drive path it claims to.
3. **Fixture LLM guessing browser-use's wire schema.** Rejected: the
   agent loop is pydantic-ai over OpenAI-compatible chat completions
   with tool calls; guessing the registered tool name/args would produce
   a fixture tuned to imagination. The fixture is developed against the
   REAL stack with request recording, iterated until the agent loop
   completes deterministically.

## Decision

- **Protocol addition `task.push` (ADR-021):** supervisor→worker
  `{v, type:"task.push", task, idempotency_key?}` sent between runs;
  worker replies `task.acked` and executes the task on the SAME
  `AgentRunner` (so `add_new_task()` continuation is exercised for
  real). The worker's serve loop becomes: run env task → then serve
  until `shutdown`, processing any `task.push` sequentially (zero or
  more). Rust side: `serve_one` gains an optional task-push channel;
  `IpcClient` gains a reader for server-initiated frames. Both sides
  get new unit tests; the existing single-run tests keep passing
  (shutdown still ends the session; no push = old behavior).
- **Attach pump (production code, `api-server`):** with a launched
  handle, connect `CdpGateway`, issue a page-scoped token,
  `ScreencastMultiplexer::activate`, spawn the forward task
  (`subscribe_viewer()` → `ViewerState.frames`), and hand the viewer
  dispatcher a `GatewayCdpSink`. Unit-tested with the CDP mock; proven
  live by the gate.
- **Acceptance crate `crates/acceptance`:** one tokio integration test
  (`m1_gate.rs`) that runs the whole chain for real: temp data root →
  storage/migrations → fixture LLM (in-process axum, OpenAI-compatible,
  request recording + scripted responses) → qualification subprocess
  (`uv run python -m host_worker.qualification`) → real Chromium via
  `ChromiumSupervisor` (pinned CfT download allowed only in the setup
  leg; `LBAP_CHROMIUM_PATH` honoured) → attach pump → full router
  (viewer + queries) on loopback → worker subprocess over real IPC
  (token file, env contract) → viewer WS client takes control,
  receives ≥1 real screencast frame, dispatches input, releases →
  `task.push` follow-up on the same runner → supervisor stop →
  relaunch on the SAME profile dir (snapshot version persists,
  `profile_sessions` row intact) → orphan-process scan (`/proc` cmdline
  match against the profile dir) → telemetry assertions (env
  hardening, loopback-only endpoints; the only non-loopback fetch in
  the whole gate is the CfT download in setup, which is provisioning,
  not telemetry — recorded as such in the evidence).
- **Evidence:** the gate writes `docs/release/M1_EVIDENCE.md` facts
  (git SHA, timestamps, per-leg results, counts) and CI keeps running
  the hermetic battery; the live gate is opt-in locally
  (`LBAP_M1_GATE=1`) exactly like the M1-08 smoke, because CI runners
  demonstrably cannot launch Chromium headlessly in their sandbox
  (learned at M1-08).

## Consequences & Verification

- Positive: M1-11 becomes a single reproducible command
  (`LBAP_M1_GATE=1 cargo test -p acceptance`) whose output IS the
  evidence; the follow-up protocol closes the last semantic gap
  between "runs" and "continued sessions".
- Trade-offs: the worker serve loop changes shape (one env task, then
  push-driven until shutdown) — covered by new Python + Rust tests;
  the fixture LLM is deterministic but schema-bound to browser-use
  1.0.9 (pinned, so stable within M1).
- Verification: new Python tests (push round-trip, continuation path),
  new Rust tests (serve_one push channel, attach pump with mock CDP),
  full battery green, live gate run recorded in M1_EVIDENCE.md, tag
  `m1-verified` on the verified commit.
