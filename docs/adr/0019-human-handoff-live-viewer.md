# ADR-019: Human-in-the-Loop Handoff & Live Viewer (M1-09)

- **Date:** 2026-12-05
- **Status:** Accepted
- **Milestone / Task:** M1-09
- **Decider:** Autonomous Agent

## Context

M1-02 already ships the hard parts this task stands on: the single CDP
Multiplexer (one `Page.startScreencast`, viewer/recorder broadcast
fan-out, ack-based), the authenticated CDP Gateway with scoped
capability tokens (`System`/`Agent`/`Viewer`; Viewer may only
`Input.insertText` — the read-only viewer law), and core-domain's
exclusive-lease discipline (`ProfileLease`). M1-08 added clone-on-use
profile working copies. Missing for M1-09: an explicit control-lease
state machine with viewport lock, typed CSS-coordinate input dispatch,
an axum WS bridge to the Web UI, the timeout-safe in-run handoff with
checkpoint fallback, and the native-window fallback.

## Options Considered

1. **Human input injected by replaying browser-use commands in the
   Python worker.** Rejected: the worker is the AGENT's process — human
   input must never route through it (PSD split-plane; the worker owns
   zero Chromium access). Human input goes Rust-side: WS → scope-checked
   gateway send.
2. **Let the Viewer scope send all `Input.*` when a human "feels"
   present.** Rejected: read-only-ness must be enforced by capability,
   not convention. New explicit `Scope::Controller` is granted ONLY while
   the `ControlLease` is human-held; the WS bridge checks
   `lease.controller` per message and the scope check is the second lock.
3. **Viewport lock by resizing Chromium on lease flips.** Rejected:
   resizing mid-run breaks agent coordinate reasoning; PSD says the
   viewport is locked DURING agent runs. The lease records
   `viewport_locked` (true while the agent controls); human control
   unlocks; the dispatcher clamps coordinates to the session viewport.
4. **Handoff by killing the agent run.** Rejected: PSD demands
   "timeout-safe in-run awaited handoff / checkpoint fallback". The
   broker parks the task on a `tokio::sync::watch` handoff point;
   takeover within the deadline → `HandedOff`; deadline hit →
   `TimedOut { checkpoint }` and the run continues from its checkpoint —
   nobody is killed.
5. **Native window via CDP window re-use of the headless browser.**
   Rejected: a headless Chromium has no window to surface. The honest
   fallback launches a visible Chromium on a FRESH clone-on-use working
   copy of the profile (M1-08 reuse), its own process group, reported
   with pid/pgid like any supervisor launch.

## Decision

- **`Scope::Controller`** (cdp/capability.rs): `Input.dispatchMouseEvent`
  (incl. `mouseWheel`), `Input.dispatchKeyEvent`, `Input.insertText`,
  `Input.dispatchTouchEvent` — the human-driving scope. Viewer stays
  read-only (`insertText` clipboard bridge only). All tests updated.
- **`control_lease.rs`**: `ControlLease { controller: None|Agent|Human,
  viewport_locked, session }`; acquire is exclusive per controller kind
  (agent-run start acquires Agent; human takeover must go through
  `request_human_takeover`); `HandoffBroker::request(session, deadline)`
  awaits a watch channel → `HandoffOutcome::HandedOff` |
  `TimedOut { checkpointed: CheckpointMark }`; checkpoint mark carries
  timestamp + the session id (durable run-state persistence is M1-11's
  end-to-end proof; the broker accepts a `CheckpointSink` callback so
  the event layer can record it).
- **`input_dispatch.rs`**: typed `HumanInput` (Mouse{type,x,y,button,
  click_count}, Key{type,key,code,text,modifiers}, Wheel{dx,dy},
  InsertText{text}) → CDP params; validates x/y against the session
  viewport (clamp + refuse out-of-range), refuses everything but
  `InsertText` unless the lease is human-held, maps wheel →
  `Input.dispatchMouseEvent{type:"mouseWheel"}`.
- **api-server viewer bridge** (`viewer.rs`): WS route
  `/api/v1/viewer/{session}` (bind stays `127.0.0.1` — web control plane
  law). Server → client: multiplexer frames as JSON
  `{kind:"frame", frame_id, data_base64, seq, metadata}` +
  lease-state announcements `{kind:"lease", controller, viewport_locked}`.
  Client → server: `{kind:"input", ...}` (scope+lease checked),
  `{kind:"take_control"}` / `{kind:"release"}`, `{kind:"insert_text",...}`
  allowed even read-only (clipboard bridge). axum gains the `ws` feature.
- **`native_window.rs`**: `NativeWindow::open(manager, supervisor, db,
  profile_id, executable, extra_args)` → clone-on-use working copy →
  `launch(headless=false, --no-first-run …)` → returns
  `NativeWindow { profile_id, window_session, working_dir, handle }`;
  the working copy dir is Rust-internal and never leaves the process.
  LaunchOptions gains `user_data_dir_override` (the window's own clone —
  Chromium locks user-data dirs per process, so the agent session's copy
  cannot be reused). Override validation is symlink-refusal +
  canonicalize + absolute (no browsers-root containment: overrides are
  trusted in-process dirs built by the ProfileManager, whose tree is a
  sibling of browsers_root); the derived-path containment defense is
  unchanged.

## Consequences & Verification

- Positive: human control is capability-enforced end-to-end; handoff can
  never wedge an agent run (bounded await + checkpoint); the native
  fallback cannot touch the canonical snapshot (fresh clone per window).
- Trade-offs: screencast frames are JSON/base64 over WS (acceptable for
  the local 127.0.0.1 hop; the recorder path stays binary-free by the
  same logic); `ControlLease` is in-process state (single-process
  supervisor is the M1 reality; M4's multi-host split revisits this).
- Debug lessons recorded as findings (all proven by real hangs/failures
  during this task): (1) the handoff protocol requires the AGENT TO
  YIELD AT THE HANDOFF POINT before the human accepts — accepting while
  control is held is refused, and a takeover timeout lets the agent
  re-acquire and continue from the checkpoint (the run is never wedged);
  (2) a `std::sync::Mutex` guard in an async test MUST be scoped — a
  guard alive across later server dispatches deadlocks a
  `#[tokio::test]` current_thread runtime (a full debug cycle went into
  finding this); (3) sequential split+flush usage of tokio-tungstenite
  against an axum WS peer can wedge — the WS test client therefore runs
  a dedicated concurrent reader task feeding an mpsc channel.
- Automated verification: capability matrix tests (Controller grants
  exactly Input.*, Viewer stays insertText-only); ControlLease unit
  tests (exclusive acquire, release discipline, viewport lock flips);
  HandoffBroker tests under `tokio::time::pause` (takeover in time →
  HandedOff; deadline → TimedOut with checkpoint mark, sink invoked);
  input dispatch tests (clamp, refusal while agent-held, wheel mapping,
  insertText allowed read-only); api-server WS round-trip test with a
  REAL WebSocket client (tokio-tungstenite) proving frame fan-out,
  lease announcements, take/release transitions, and read-only refusal;
  native-window test with a fake executable proving clone dir + flags +
  registry linkage. Full gates re-run: Rust fmt/clippy/tests, Python
  suite untouched-but-green, UI typecheck/lint/test/build, strict check.
