# ADR-057: M7-01 — Real Worker Wiring for Runs, Workflows & Teams

- **Status:** Accepted (2026-12-09)
- **Task:** M7-01 — replace the honest-but-dead `UnavailableRunner` /
  `UnavailableTaskRunner` defaults with REAL execution: managed
  Chromium sessions + `python/host_worker` processes over
  `agent-runtime::ipc_server`, streaming events/artifacts/usage and
  `add_new_task()` follow-ups into SQLite with clean teardown.

## Context

The M1 acceptance gate proved the full stack end-to-end: a REAL
Chromium tree, a REAL `uv run python -m host_worker.worker --serve`
process, a fixture LLM, and `SessionIpcServer` +
`StorageSessionHandler` persisting completed runs and events — but
the CONTROL PLANE itself never drove that stack: `create_run`
queued a row and returned, and workflow/team execution reported WHY
it could not run. The seams all existed (`ControlPlaneConfig`
already carries `worker_dir` + `uv`; the M1 gate hard-codes the
exact env contract the worker speaks: `LBAP_IPC_SOCKET`,
`LBAP_IPC_TOKEN_FILE`, `LBAP_SESSION_CDP_URL` (the DevTools **HTTP**
endpoint — the worker discovers the page socket itself),
`LBAP_MODEL_SPEC_JSON`, `LBAP_RUN_TASK`, `LBAP_SKILLS[_DIR]`).

## Decision

1. **`PinnedRunHandler`** (agent-runtime): a `SessionHandler`
   anchored to the run row the API ALREADY created (v4 `create_run`
   persists `queued` + the SDK's `run.created` poll anchor before
   any worker exists). `run_start` returns the pinned id instead of
   inserting a second row; turn/event/done logic is shared with
   `StorageSessionHandler` via extracted free functions, so both
   handlers evolve the same legal state graph. `run_done` on an
   already-terminal run with the SAME terminal state is idempotent
   (the API's cancel route may have transitioned first).

2. **`api-server::runner::HostWorkerRuntime`** owns one drive:
   - availability = `uv` resolved + `LBAP_WORKER_DIR` (or the
     default checkout) exists with `worker.py` + a Chromium
     executable resolves (`browser_rt.executable`). The Chromium
     requirement keeps hermetic environments (CI, `cargo test`
     without a browser) exactly as deterministic as today —
     `Unavailable*` keeps reporting honestly there.
   - `drive_run`: resolve the session's live browser cdp port or
     launch a MANAGED headless tree (profile lease + supervisor +
     `browser_rt.live` registration — the same primitives as the
     browsers handler, minus viewer attach), bind
     `SessionIpcServer` under `data_root/worker-runs/<run_id>`,
     spawn `uv run --frozen python -m host_worker.worker --serve`
     (kill-on-drop child, registered for cancel), serve
     `PinnedRunHandler` with the follow-up task queue (the M1
     `add_new_task` contract), reap the child politely (kill after
     a grace timeout), and force-fail the run ONLY if the IPC
     surface itself broke — the worker owns its own verdicts.
   - `cancel(run_id)`: SIGKILL the child; the closed socket ends
     the serve loop; the run lands `cancelled`.
   - Step/team runners implement the EXISTING sync traits via
     `tokio::task::block_in_place` + `Handle::block_on` (the
     workflow engine calls `runner.run` from inside async
     handlers on the multi-thread runtime; this is the sanctioned
     offload). A team task's final result is written to the
     session workspace and returned as a sha256-anchored
     `ProduceInput` the ledger can verify.

3. **Wiring** (single construction point, zero churn on ~25
   `ControlPlaneState` literals): `BrowserRuntimeState` gains the
   worker slot (`OnceLock`), installed in
   `control_plane_router_in`; `step_runner`/`task_runner` become
   real impls there when the worker is available, `Unavailable*`
   otherwise. `create_run` spawns `drive_run` AFTER the 201
   (queued status returns immediately — the SDK contract holds);
   `cancel_run` additionally signals the runtime.

## Consequences

- `POST /api/v4/runs` now produces a REAL completed run with real
  events, usage, and results when the host can run workers — and
  still an honest `queued -> failed` audit trail when it cannot.
- The worker process is the SAME binary the M1 gate proved;
  no protocol changes.
- Honest scope: per-run auto-provisioning launches a headless
  browser WITHOUT the viewer screencast pump (worker drives CDP
  directly); viewer attach for auto-launched runs converges with
  M7-08's UI Live Viewer work. Sequential `add_new_task()`
  follow-ups ride the existing `serve_with_tasks` queue; the v4
  API gains a follow-up surface in M8.
