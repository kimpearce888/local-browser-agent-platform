# Milestone 1 — End-to-End Test Evidence (append per task; final review at M1 completion)

## M1-03 — Chromium supervisor: pinned CfT install + process-group teardown (2026-12-04)

### Real-download pin verification (no invented hashes)
- Google CfT metadata audited live: `known-good-versions-with-downloads.json`
  (2,683 versions) — download entries carry `{platform, url}` only, **no
  sha256**. Same for `last-known-good-versions-with-downloads.json`.
- Pinned artifact downloaded for real:
  `https://storage.googleapis.com/chrome-for-testing-public/158.0.8127.107/linux64/chrome-linux64.zip`
  → 208,053,173 bytes → **SHA-256
  `6cd5523dce2a8fe69e1578f36602afcee2ddda3d89ca8030abe25d60929353f7`**
  computed twice independently (Python hashlib + `sha256sum`) and committed
  in `crates/browser-runtime/browsers.lock.json` (embedded via
  `include_str!`).

### Live binary smoke (real Chromium, not a mock)
- Extracted the pinned zip in the sandbox; headless launch initially ABORTED
  (`posix_spawn chrome_crashpad_handler: Permission denied`) — root cause:
  the Python extractor dropped Unix modes. Restoring exec bits fixed it;
  the Rust installer now repairs exec bits over the whole install tree
  (pitfall #16).
- With exec bits right, headless Chromium 158.0.8127.107 launched and wrote
  `DevToolsActivePort` (port + `/devtools/browser/<uuid>` WS path) —
  dbus errors in the log are non-fatal noise.
- `cargo test -p browser-runtime live_chromium_smoke_when_available` with
  `LBAP_CHROMIUM_PATH=<pinned binary>`: **ok** — launch with acquired
  `ProfileLease` → DevToolsActivePort parsed → `stop` reaped the tree →
  lease released.

### Gate runs (all exit 0)
- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace` → **92 passed, 0 failed** (browser-runtime 3→20)
- Hermetic CI parity: without `LBAP_CHROMIUM_PATH` the live smoke reports
  an honest SKIP; no download runs in CI (`allow_download=false`).
- `uv run --frozen ruff check .` + `pytest` → 21 passed;
  `pnpm typecheck && lint && test && build` → green (2 tests).
- `python3 scripts/agent_status.py --strict` → PASSED (0 stubs).

### Off-line installer flow proof (fixture zips, no network)
- Digest gate refuses a single flipped byte BEFORE any extraction; cache
  reuse performs zero refetch; a corrupted cached binary self-heals via a
  fresh verified download; unpinned platform / version drift are refused.
- Process-group tests prove grandchild death (`/proc/<pid>` gone) after
  teardown and SIGTERM-ignoring trees escalate to SIGKILL within grace.

## M1-04 — Authenticated CDP Gateway + single screencast multiplexer (2026-12-04)

### Protocol facts established
- Browser-wide DevTools socket requires `Target.getTargets` →
  `Target.attachToTarget(flatten=true)` before any `Page.*` command; the
  gateway performs this handshake exactly once and routes with the cached
  `sessionId` (test asserts the second command reuses it — one handshake).
- Multiplexer subscribes to gateway events BEFORE sending
  `Page.startScreencast` — the first frame can never be lost to a subscribe
  race (structural guarantee, documented in ADR-014).

### Real WebSocket I/O tests (no Chromium, no network)
- `cdp/mock.rs`: in-process WS CDP server with scripted actions
  (`Emit`/`ExpectMethod`+capture/`ExpectMethodError`/`Barrier`);
  protocol violations are recorded and asserted empty.
- Gateway: attach handshake + session routing; scope enforcement end-to-end
  (Viewer denied `Runtime.evaluate`, allowed `Input.insertText`; Agent
  denied `Page.startScreencast`); unknown/revoked tokens rejected; events
  broadcast to multiple subscribers with sessionId; remote CDP errors
  surface as typed errors; connection drop fails pending + `is_closed()`;
  non-loopback (incl. `169.254.169.254`) refused before any I/O.
- Multiplexer: config captured on the wire (jpeg/60/1280x720/everyNth);
  frame fans out to viewer+recorder and is acked by `frameId`; double
  activate refused; deactivate → `Page.stopScreencast`; 4 frames into a
  capacity-2 channel → first recv is `Lagged(2)` then f3/f4, with ALL 4
  acks delivered (bounded backpressure without starving the encoder);
  unrelated events ignored without breaking the pump.

### Gate runs (all exit 0)
- `cargo fmt --check`, `cargo clippy --workspace --all-targets -D warnings`
- `cargo test --workspace` → **114 passed, 0 failed** (browser-runtime 20→42)
- Python ruff+pytest 21; UI typecheck/lint/2 tests/build; strict PASS.

## M1-05 — Authenticated lbap.ipc.v1 session Unix socket + worker execution layer (2026-12-05)

### Auth model (never argv)
- Supervisor binds `<session>/ipc.sock` (dir 0700, stale socket removed),
  writes `<session>/ipc.token` at 0600 (128-bit OS-random).
- `SO_PEERCRED` verifies the peer's UID == supervisor UID BEFORE any
  protocol byte; hello carries protocol + one-time token; mismatches get
  typed error frames then close.
- Python resolves the token from `LBAP_IPC_TOKEN_FD` (inherited FD) or
  `LBAP_IPC_TOKEN_FILE` (mode verified 0600, wider refused).

### Durable writes through the legal graph (ADR-012 invariant held)
- run.start → RunStore::create (idempotent on key; retry returns same id,
  no re-transition) → created→validating→queued + RunCreated + 2×RunStateChanged.
- run.turn → queued→provisioning→running (repeat turns add only
  LlmTurnStarted) ; run.event → RunOutputItem with durable sequence acked
  to the worker; run.done → running→terminal + final_result/usage via
  separate setters; is_successful stays None (judge's job).

### browser-use 1.0.9 API pinned by reading installed source
- Browser(cdp_url=, keep_alive=) direct kwargs; Agent(task, llm, *,
  browser=, tools=, web_search=, max_context_chars=, judge=);
  add_new_task() sync, next run() continues; Tools() takes no kwargs,
  custom actions via @tools.action; run() non-streaming ->
  AgentHistoryList.final_result(); **Agent rejects duck-typed LLMs —
  llm must be a Pydantic AI Model** (caught by the real-construction
  smoke; model_factory builds OpenAIChatModel, verified offline).

### Real tests (no browser, no LLM server)
- Rust (agent-runtime 15→24): handshake/auth/protocol mismatch, FULL
  lifecycle persisting rows + 9 event kinds in asserted order,
  idempotent restart, unknown outcome → internal error frame,
  unknown type → bad_request + connection survives, oversized frame
  rejected unallocated, 0700/0600 perms + drop cleanup, sequential
  worker turnover, byte golden vector.
- Python (21→44): client flow over real UDS, token FD/0600 paths,
  byte golden vector (same bytes as Rust), runner invariants
  (one-Browser/one-Agent kwargs exact, add_new_task continuation,
  lock-serialization proof via overlap counter, failure→failed),
  REAL pinned 1.0.9 construction smoke (Browser/Agent/Tools + local
  search action), local search honesty.
- Cross-language: `scripts/cross_language_ipc_demo.sh` ran GREEN —
  Rust ipc_session_demo (0600 token + SO_PEERCRED + in-memory storage)
  served the Python client through run accepted → turn ack → event ack
  → done ack → bye; output recorded:
  `READY /tmp/lbap-ipc-demo.*/session/ipc.sock` …
  `{"status":"ok","final_result":"demo run completed over a real Rust server"}`
  `SERVED shutdown`.

### Gate runs (all exit 0)
- cargo fmt --check; clippy -D warnings; `cargo test --workspace` →
  **125 passed** (agent-runtime 24, browser-runtime 42, others unchanged)
- ruff check+format clean; pytest 44; UI typecheck/lint/2 tests/build;
  agent_status --strict PASS.

## M1-06 — Loopback provider discovery engine + explicit dialect (2026-12-05)

### Upstream shapes pinned from primary docs (not memory)
- LM Studio v1 REST (lmstudio.ai/docs/developer/rest/list): models[]
  entries are keyed by `key`; loaded state = loaded_instances[];
  ctx policy: LOADED instance config.context_length wins,
  max_context_length fallback; vision via capabilities.vision.
- Ollama (ollama docs api.md): /api/tags models[] (name/model/digest/
  details); /api/show model_info["<arch>.context_length"] (e.g.
  llama.context_length: 8192) + capabilities ["completion","vision"].
- OpenAI-compatible family: {"data":[{id, max_model_len?}]} — absence
  of max_model_len tolerated.

### Implementation facts
- Zero new runtime deps: probe client is GET/POST-JSON over tokio
  TcpStream with Connection: close and 5s timeouts (loopback-only by
  design; no TLS surface to configure).
- validate_loopback_url mirrors ADR-014: only 127.0.0.1/localhost/[::1]
  over plain http:// — rejection happens BEFORE any network byte
  (test asserts no request reaches a fixture for non-loopback URLs).
- Unsloth Studio: engine refuses to probe with no bearer configured;
  the exact "Bearer sk-unsloth-..." header is asserted on the wire;
  fixture 401s without it.
- Dialect explicit (Dialect::OpenAi|Anthropic): Unsloth defaults
  anthropic (its native /v1/messages surface), others openai; URL
  sniffing variant was caught in self-review and rejected.
- ResolvedModelSpec.to_worker_json() = LBAP_MODEL_SPEC_JSON contract;
  python/tests/test_model_factory.py builds a REAL OpenAIChatModel from
  the Rust fixture JSON (parity proven on both languages).

### Real HTTP tests (in-process axum fixtures on 127.0.0.1:0)
- LM Studio v1 full shape: 3 models, loaded ctx 4096 (not 262144),
  unloaded fallback 131072, embedding type surfaced, vision flag.
- Ollama: tags→show sequence, ctx 8192 from llama.context_length,
  vision from capabilities.
- Unsloth: no-bearer refusal (zero requests sent), bearer probe OK.
- vLLM/SGLang/llama.cpp/generic: max_model_len mapping, absence tolerated.
- Non-loopback + https + ws + bad-port URLs → typed NonLoopback error.
- Unreachable port → typed Http error; malformed shape → Json error.

### Gate runs (all exit 0)
- cargo fmt --check; clippy -D warnings; cargo test --workspace →
  **136 passed** (agent-runtime 36)
- ruff check+format clean; pytest **47**; UI typecheck/lint/2 tests/build;
  agent_status --strict PASS.

## M1-07 — Local-LLM Reliability Layer (2026-12-05)

### Facts established from pinned sources
- browser-use 1.0.9 agent/service.py:270 + loop.py:136,207: `use_vision=False`
  = no screenshot reaches the model + "read the page as text" annotation —
  the Text-Only DOM Mode seam already exists upstream.
- PSD §3.1: judge=False on Agent + separate post-run judge call.
- pydantic-ai 2.66 TestModel: custom_output_args for structured output.

### Implementation facts
- worker.resolve_ctx_tokens: spec ctx_tokens authoritative (live server
  metadata, ADR-016), env fallback, None → stock 240k. Parity test:
  8192 tokens → 17694 chars on BOTH languages.
- slot_scheduler.rs: per-(provider,model) semaphores, RAII SlotPermit,
  loaded-first stable ordering, acquire_among blocks on the loaded
  candidate when ALL candidates are saturated (timeout-proven, never
  steals a second VRAM slot).
- search_backends.py: SearXNG JSON API + DuckDuckGo Lite HTML
  (stdlib html.parser); configure_from_env wired into serve_once with
  typed startup errors; off/unset keeps honest "unavailable".
- judge.py: JudgeVerdict(is_successful nullable, is_done, reasons);
  broken judge → uncertain verdict with reason; Agent construction
  inside the try (test with a non-iterable model object proves it).
- qualification.py: 9 capability fields; unreachable → short-circuit
  with nulls; vision null = not applicable; streaming_cancel = first SSE
  chunk then early close; CLI writes results JSON.

### Real tests
- Rust 142 tests exit 0 (6 new slot-scheduler tokio tests).
- Python 76 tests exit 0 (29 new: 8 reliability + 11 search fixtures +
  5 judge + 5 qualification). Search + qualification suites run against
  REAL local HTTP servers (ThreadingHTTPServer on 127.0.0.1:0),
  including SSE streaming and a 500-error route.
- clippy -D warnings clean; cargo fmt --check clean; ruff clean;
  UI typecheck/lint/tests/build green; agent_status --strict PASS.

## M1-08 — Persistent Chromium Profiles & Profile Manager (2026-12-05)

### Facts established from pinned sources
- browser-use 1.0.x REMOVED BrowserProfile (`browser_use.browser.profile`
  raises a migration note); options go straight into `Browser(...)` kwargs
  (full signature captured: kind/profile/headless/user_data_dir/…).
- age 0.11.5 API verified from its registry source: Encryptor::
  with_user_passphrase(SecretString), passphrase decrypt via
  age::scrypt::Identity, armor via age::armor::ArmoredWriter::wrap_output
  (NOT automatic) + ArmoredReader on import.
- Migration 1's doc-comment claimed a "workspace profiles table" its SQL
  never created — the seam was an overstatement; migration 3 supplies it.

### Implementation facts
- FS layout: profiles/<id>/snapshots/v<N> (immutable canonical) +
  working/<id>/<session> (clone-on-use). Symlinks/specials never copied.
- Commit = strip caches → atomic rename v(expected+1) → DB CAS; CAS loss
  rolls the disk back (test proves the working copy survives a loss).
- Export/import: zip(deflate) + lbap_profile.json manifest, age
  passphrase encryption, ASCII armor; wrong passphrase = honest Decrypt
  error; zip-slip (../, absolute, backslash) refused pre-write.
- Worker: LBAP_SESSION_BROWSER_JSON 3-key allowlist; forbidden keys are
  loud startup errors (PSD §4 split-sandbox law).

### Real tests
- Rust 153 tests exit 0 (11 new); clippy -D warnings + fmt clean.
- CI lesson (M1-08 first run): ubuntu runner images now ship a Chrome
  binary, so the old 'skip when undetectable' live-smoke turned into a
  real failing launch (DevToolsTimeout). Detectable ≠ launchable — the
  smoke is now strictly opt-in via LBAP_LIVE_CHROMIUM_SMOKE=1.
- Python 83 tests exit 0 (7 new); ruff clean.
- UI typecheck/lint/tests/build green; agent_status --strict PASS.

## M1-09 — Human-in-the-Loop Handoff & Live Viewer (2026-12-05)

### Implementation facts
- `Scope::Controller` (capability.rs): exact Input-dispatch surface
  (dispatchMouseEvent incl. wheel, dispatchKeyEvent, dispatchTouchEvent,
  insertText); Viewer stays insertText-only (read-only + clipboard/IME
  bridge). Double enforcement: bridge policy + gateway scope check.
- ControlLease: exclusive Agent|Human control, viewport lock tracks the
  agent, begin_takeover → standalone TakeoverWaiter (no lease borrow
  held across the await), accept requires the agent yielded first;
  timeout → CheckpointSink + agent re-acquires (run continues).
- InputDispatcher: CSS coords → Input.* params, viewport-clamped
  refusal with bounds, insertText allowed read-only.
- api-server viewer bridge (`viewer.rs`): WS `/api/v1/viewer/{session}`;
  frames from the multiplexer fan-out as JSON; lease announcements;
  take_control/release; input gated by lease + effective-scope check;
  lag surfaced (`{kind:"lagged"}`), never hidden. Injectable CdpSink
  (prod = GatewayCdpSink over the System sender).
- NativeWindow fallback: fresh clone-on-use per window (visible launch,
  user_data_dir_override in LaunchOptions; override validation =
  symlink refusal + canonicalize + absolute — browsers-root containment
  applies only to derived paths, overrides are trusted in-process dirs).
- UI: viewer.ts (ViewerClient, frame rendering, pointer/keyboard/wheel
  mapping to CSS coords, lease-status UX with viewport-lock affordance).

### Real tests (+18 Rust, +5 UI)
- Rust 171/0, clippy -D warnings clean, fmt clean; Python 83/0; UI
  typecheck/lint/10 tests/build; strict PASS.
- WS round-trip with a REAL WebSocket client (tokio-tungstenite) proves
  frame fan-out, lease announcements, exclusive take_control, refusal
  wording, viewport-clamped error, read-only insert bridge.
- Debug lessons (recorded in ADR-019): agent-yields-first handoff
  protocol; scoped std::sync::Mutex guards in async tests; concurrent
  reader task for WS test clients.

## M1-10 — Local Web Control Plane (2026-12-05)

### Implementation facts (ADR-020: READ-ONLY /api/v1 read model)
- storage: `Runs::list(db, project, limit)` (newest-first, limit clamped
  1..=500) + `Profiles::sessions(db)` (distinct (profile, session) pairs,
  newest usage first) — 2 new unit tests.
- api-server `queries.rs`: GET-only `/api/v1/{diagnostics,browsers,
  profiles,sessions,runs,runs/{id},runs/{id}/events,models,agents}` over
  `ControlPlaneState { db, config, meta }` with INJECTED config
  (hermetic; env resolved in main()). Diagnostics = typed checks
  (data dir writable, browser cache, chromium resolve with
  allow_download=false, worker+uv presence, provider TCP probes 300ms);
  `ready` = every REQUIRED check fully ok (a warn blocks the wizard).
  main() opens `<default_store_root>/control_plane.sqlite`, applies
  migrations, mounts queries + viewer bridge; falls back to base router
  with an honest stderr note if the Db cannot open.
- models endpoint: live agent-runtime `discover()` per provider
  (loopback-validated), unreachable provider → reachable:false + detail,
  never an error. agents endpoint: REAL agent-runtime constants (clamp
  factors, dialects, worker modules). Zero invented facts.
- ui: `controlPlane.ts` typed client; `lib/control.ts` pure logic
  (hash router with overview fallback, wizard state machine — cursor
  parks at first blocked required step, overview aggregate with
  unknown≠false readiness); `views.ts` nine renderers with explicit
  loading/error/empty/data states; mutation affordances render DISABLED
  with M1-11 labels. Live Viewer mounted in Overview + Runs views
  (WS connects only while visible).
- React deviation recorded: vanilla TS kept (working viewer code, zero
  runtime deps; React can land in M2 when views grow state-heavy).

### Real tests (+5 Rust, +8 UI)
- Rust 176/0 (fmt, clippy -D warnings clean); Python 83/0; UI
  typecheck/lint/18 tests/build; strict PASS. Endpoint tests drive the
  real router with a seeded in-memory Db (profiles/sessions/runs/events
  + unknown-run typed error); diagnostics test covers ok/warn/fail
  including a LIVE listener probe and an unreachable port; wizard/
  overview/router unit tests.
