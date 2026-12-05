# ADR-020: Local Web Control Plane — Read-Only `/api/v1` + Nine Views (M1-10)

- **Date:** 2026-12-05
- **Status:** Accepted
- **Milestone / Task:** M1-10
- **Decider:** Autonomous Agent

## Context

M1-09 left the Live Viewer WS bridge tested and ready; `ui/` is a
vanilla-TypeScript/Vite app (status line + viewer), and `/api/v1` serves
only `/healthz` + `/meta`. TODO M1-10 demands the full local web control
plane: Setup Wizard, Overview, Agents, Runs & Live Viewer, Sessions,
Browsers, Profiles, Models & Qualification, and Diagnostics. Real data
sources already exist: storage (`runs`, `profiles`, `profile_sessions`,
`run_events` tables), agent-runtime (`discover()` model listing, clamp
constants), browser-runtime (`resolve_executable`, cache root via
`LBAP_BROWSERS_DIR`/XDG), and storage's `default_store_root()`.

## Options Considered

1. **Adopt React per the PSD directory sketch.** Rejected for M1: the
   shipped `ui/` is vanilla TS with green tests and zero runtime deps;
   swapping frameworks now would rewrite working viewer code and add
   supply-chain surface for zero M1 value. The PSD sketch names the
   stack direction (TS/Vite — kept); React can land in M2 when views
   grow state-heavy. Recorded as a conscious deviation.
2. **Make the control plane mutative now (create profiles, launch
   browsers, start runs from the UI).** Rejected: M1-11 owns the
   end-to-end acceptance flow (setup → qualify → run → takeover);
   M1-10's contract is observation + setup guidance. Every mutation
   added before the acceptance gate would be un-verified against the
   real flow. All `/api/v1` read-model routes are GET-only.
3. **Diagnostics reading global env vars directly in handlers.**
   Rejected (untestable/hermeticity): all checks resolve through an
   explicit `ControlPlaneConfig` resolved in `main()` (env defaults,
   override-able), so tests inject config — same pattern as
   `LaunchOptions`.
4. **Model discovery hitting arbitrary endpoints.** Rejected: discovery
   targets the operator's configured local providers only (LM Studio /
   Ollama loopback defaults; OpenAI-compatible base URLs count as
   operator configuration). Nothing auto-phones home; the zero-outbound
   telemetry law is untouched.

## Decision

- **Read-model endpoints (GET-only)** under `/api/v1`, all backed by
  real state: `diagnostics`, `browsers`, `profiles`, `sessions`, `runs`
  (`?project=&limit=`), `runs/{id}`, `runs/{id}/events`, `models`,
  `agents`. Overview is a client-side aggregate of these (no endpoint).
- **Storage additions**: `Runs::list(db, project, limit)` (ordered by
  `created_at DESC`) and `Profiles::sessions(db)` (distinct sessions
  joined with their profile links). Both unit-tested.
- **`ControlPlaneState { db, config, meta }`**: `main()` opens
  `<default_store_root>/control_plane.sqlite`, applies migrations, and
  resolves config from env (`LBAP_DATA_DIR`, `LBAP_BROWSERS_DIR`,
  `LBAP_CHROMIUM_PATH`, `LBAP_WORKER_DIR`, provider URLs). The viewer
  route (M1-09) stays mounted via the merge pattern.
- **Diagnostics = array of typed checks** `{id,label,status,detail}`
  (ok/warn/fail): db open, data dir writable, browser cache root,
  Chromium executable resolvable (allow_download=false — report, never
  download from a GET), worker present (`uv` + `worker.py`), LM Studio
  and Ollama TCP-reachable (300ms timeout, loopback defaults), meta.
  The Setup Wizard is the UI state machine over these checks
  (sequential steps, failed required checks block progression, "re-run"
  re-queries diagnostics); wizard completion is a UI state, not server
  state, until M1-11's real flow.
- **Browsers**: executable resolution result + cache root + supervisor
  launch defaults. **Models**: live `discover()` snapshot + provider
  config summary. **Agents**: the real agent contract (clamp factors
  and limits, dialects, judge role, worker module list) — constants
  from agent-runtime, nothing invented.

## Consequences & Verification

- Positive: the operator sees every M1 fact in one local page; the
  acceptance gate (M1-11) can drive its flow against the same read
  model; hermetic tests (injected config, seeded in-memory Db).
- Trade-offs: read-only UI until M1-11 (stated in the UI itself —
  mutation actions render disabled with "M1-11" labels rather than
  pretending); diagnostics TCP probes add ≤600ms worst case per GET of
  `/diagnostics` (acceptable; `/meta` and list endpoints stay probe-free).
- Automated verification: storage list/sessions tests; per-endpoint
  api-server tests (seeded in-memory Db + injected config, including a
  diagnostics test with deliberately failing checks and one with an
  unreachable provider port); UI unit tests for the wizard reducer,
  overview aggregation, and response mappers; full gate battery
  (Rust fmt/clippy/test, Python suite, UI typecheck/lint/test/build,
  `agent_status --strict`).
