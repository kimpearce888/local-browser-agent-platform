# ADR-015: Authenticated lbap.ipc.v1 Session Unix Socket + Worker Execution Layer (M1-05)

- **Date:** 2026-12-04/05
- **Status:** Accepted
- **Milestone / Task:** M1-05
- **Decider:** Autonomous Agent

## Context

PSD §3.1: the worker connects to the Rust supervisor over the session Unix
socket (`lbap.ipc.v1`, length-prefixed JSON) with a one-time token passed
over an inherited FD or a `0600` secret file — **never argv** — and wraps
pinned browser-use 1.0.9 via `Browser(cdp_url=..., keep_alive=...)` with
telemetry disabled before import, `web_search=False` + a local search tool,
one-Agent-one-Browser, and sequential `add_new_task()`. ADR-012 requires
the supervisor to write durable run rows where result setters never flip
`run_status`. The framing (`ipc.rs` / `ipc.py`) already existed from M1-01.

API facts pinned by READING the installed 1.0.9 source in the locked venv
(not from memory or docs): `Browser(cdp_url=, keep_alive=)` are direct
constructor kwargs; `Agent(task, llm, *, browser=, tools=, web_search=,
max_context_chars=, judge=)`; `add_new_task(task)` is SYNCHRONOUS and
"the next run() continues this conversation"; `Tools()` takes no kwargs —
custom actions register via `@tools.action("desc")`; `Agent.run(max_steps,
timeout) -> AgentHistoryList` is non-streaming with `history.final_result()`;
**the Agent rejects duck-typed LLMs — `llm` must be a Pydantic AI Model**
(the real-construction smoke test caught this; `model_factory.py` builds
`OpenAIChatModel` for LM Studio/Ollama/vLLM-style base URLs, verified to
construct offline).

## Options Considered

1. **Run direction — supervisor-initiated runs.** Rejected for M1-05: the
   supervisor's run-driver loop is M1-06 scope; building it now would
   couple two tasks.
2. **Run direction — worker-initiated (chosen).** The worker announces
   `run.start` (with idempotency key), begins turns, streams `run.event`
   frames, reports `run.done`; the supervisor persists everything through
   the legal `RunState` graph. Message TYPE constants are role-agnostic so
   M1-06 can add supervisor-initiated dispatch without a protocol break.
3. **JWT/structured tokens.** Rejected: the token never leaves process
   boundaries; an opaque 128-bit OS-random secret (getrandom) in a
   supervisor-held registry plus a 0600 file is simpler and unforgeable.
4. **Streaming run events through `Agent.run`.** Not available in 1.0.9
   (returns history); the runner emits coarse events (turn started/finished)
   per turn, the honest surface the pinned version exposes.

## Decision

- **Rust server** (`agent-runtime/src/ipc_server.rs`, `#[cfg(unix)]`):
  `SessionIpcServer::bind(session_dir)` creates the dir at 0700, binds
  `ipc.sock` (stale file removed first), writes `ipc.token` at 0600.
  `serve_one` accepts exactly one connection, checks the peer's UID via
  `SO_PEERCRED` before interpreting any byte, validates `hello`
  (protocol + one-time token) and replies `hello_ok` or a typed error
  frame (`auth_failed` / `protocol_mismatch`) then closes. Dispatch loop:
  `ping→pong`, `shutdown→bye`, `run.start→run.accepted`, `run.turn→
  run.turn_ack`, `run.event→run.event_ack{sequence}` (durable per-run
  sequence), `run.done→run.done_ack`, unknown types → `bad_request` (the
  connection survives; handler errors → `internal`). Oversized frames are
  rejected without allocating. Drop removes the socket file.
- **Durable handler** (`session_handler.rs`): `StorageSessionHandler` maps
  worker requests onto `RunStore`/`EventStore` through ONLY legal
  transitions — start: created→validating→queued (+`RunCreated`); turn:
  queued→provisioning→running (repeat turns while `Running` add only
  `LlmTurnStarted`); done: running→terminal (`completed/failed/timed_out/
  cancelled`) + `set_final_result`/`set_usage` as SEPARATE setters —
  `is_successful` stays None (judge's job, ADR-012). Idempotent
  `run.start` returns the same run id without re-transitioning.
- **Python client** (`host_worker/ipc_client.py`): asyncio UDS client with
  token resolution from `LBAP_IPC_TOKEN_FD` (inherited FD) or
  `LBAP_IPC_TOKEN_FILE` (mode verified 0600 — wider modes refused), typed
  errors (`IpcAuthError`, `IpcProtocolError`, `IpcServerError`,
  `TokenSourceError`), and typed ops (`start_run/begin_turn/emit_event/
  finish_run/shutdown`).
- **Worker execution layer** (`agent_runner.py`): lazy, gate-guarded
  browser_use import (`assert_telemetry_hostile` before import); one
  `Browser(cdp_url=, keep_alive=)` + one `Agent` per session; turns
  serialized by an asyncio lock with second+ turns via sync
  `add_new_task()`; `web_search=False`; LBAP local search action
  registered on real `Tools` (`local_search.py`, pluggable backend,
  honest "unavailable" answer by default); `max_context_chars` from the
  Rust-agreed clamp; `judge=not independent_judge`; NO `timeout=` passed
  to `run()` (Rust owns the active timer per PSD §3.1); failures become
  `failed` outcomes, never session crashes. `model_factory.py` builds the
  Pydantic AI model the pinned Agent requires.
- **Worker entrypoint**: `python -m host_worker --serve` runs the
  self-check, resolves env config (socket, token, cdp_url, model spec,
  ctx tokens, task, idempotency key), executes one announced run,
  shutdown, exits non-zero on failed outcomes. Missing env is reported as
  typed errors, never half-started runs.
- **Cross-language lockstep**: golden canonical frame (sorted keys, no
  whitespace, raw UTF-8, 4-byte BE length) asserted BYTE-IDENTICAL in both
  suites (`golden_canonical_frame_bytes_match_python` ↔
  `test_golden_canonical_frame_bytes_match_rust`), plus a REAL end-to-end
  demo: Rust `examples/ipc_session_demo.rs` (0600 token + SO_PEERCRED +
  in-memory storage) served the Python client through a full run lifecycle
  (run accepted → turn ack → 1 event ack → done ack → shutdown/bye) —
  run locally, recorded in M1_EVIDENCE.

## Consequences & Verification

- Positive impacts: the M1-06 supervisor can drive sessions over the same
  frame types; every run/event lands in SQLite through the legal graph;
  auth holds even if the socket path leaks (token + same-UID check); the
  execution layer is fully injectable so tests need no browser and no LLM.
- Trade-offs: one connection served at a time per session (by design);
  worker-initiated runs move the "who drives" decision to M1-06; local
  search backend defaults to an honest unavailable answer until a
  split-plane backend is configured.
- Automated verification: **Rust 125 tests exit 0** (agent-runtime 15→24:
  hello/auth/protocol mismatch, full lifecycle with durable rows + 9
  asserted event kinds in order, idempotent restart, unknown outcome,
  unknown type survival, oversized frame, 0700/0600 perms + drop cleanup,
  sequential worker turnover, golden vector); **Python 44 tests exit 0**
  (client flow over real UDS incl. token FD/0600 paths, byte golden
  vector, runner invariants incl. lock-serialization proof, REAL pinned
  1.0.9 construction smoke, local search honesty); ruff clean + formatted;
  clippy `-D warnings` clean; UI 2 tests + build; strict PASS; and the
  cross-language demo script ran green end-to-end.
