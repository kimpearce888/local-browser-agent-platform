# Execution Progress Dashboard — LBAP v5.0

- **Current Phase:** Milestone 1 — Core Local Agent + Browser Infra + Local LLM Excellence
- **Active Milestone:** Milestone 1 (M0 gate PASSED, tagged `m0-verified`)
- **Active Task:** `M1-03` (browser-runtime Chromium manager: pinned Chromium-for-Testing download w/ SHA-256, Rust-owned process groups, dedicated user_data_dir, profile write leases, clean teardown)
- **Overall Completion:** 16 / 41 tasks verified complete (M1-11 in progress)
- **Last Pushed Git Commit:** see HANDOVER.md (updated every turn)
- **GitHub Actions CI:** rust-workspace + agent-hygiene + python-worker green; web-ui job GREEN on `e01bebd` (all 4 CI jobs success)
- **Open Blockers:** 0

## Milestone Rollup

| Milestone | Status | Done / Total | Gate Tag |
|---|---|---:|---|
| M0: Bootstrap & Research Lock | **PASSED** | 6 / 6 | `m0-verified` ✓ |
| M1: Core Local Agent & Local LLMs | Active | 10 / 11 | `m1-verified` (pending) |
| M2: Cloud V4 Parity, CLI & MCP | Queued | 0 / 10 | `m2-verified` (pending) |
| M3: Split-Sandbox, Vault & Teams | Queued | 0 / 8 | `m3-verified` (pending) |
| M4: Server, Cluster & Packaging | Queued | 0 / 6 | `v1.0.0` (pending) |

## Session Execution Log

| Session # | Date (UTC) | Git Commit(s) | Tasks Completed | Verification Run | Notes |
|---|---|---|---|---|---|
| 0 | 2026-12-05 | Initial starter | GitHub handover kit initialized | `agent_status.py --strict` PASSED | Ready for `chat.z.ai` kickoff via `START_PROMPT_CHAT_Z_AI.md` |
| 1 | 2026-12-04 | `2d333b7`, `c99227f`, `fee02db` | M0-01…M0-06 (6) | Rust 48 tests, Python 21 tests, UI 2 tests, all gates exit 0 | Sandbox had no rustc/pnpm — installed; browser-use pinned 1.0.9 (PyPI truth, ADR-009); Cloud V4 OpenAPI vendored w/ SHA-256 |
| 1 (cont.) | 2026-12-04 | `2f35c2b` | M1-01 + CI-fix (2) | Rust 57 tests exit 0; clippy `-D warnings` clean | core-domain entity set + exclusive leases landed; web-ui CI job fixed via `packageManager: pnpm@9.15.9` |
| 2 | 2026-12-04 | `d5c0e03` | M1-02 (1) | Rust 75 tests exit 0 (storage 8→25), Python 21, UI 2 + build — all re-run on rebuilt sandbox | Sandbox fully recycled (repo+toolchain gone) — restored from GitHub; runs table + RunStore + ArtifactStore + ADR-012 landed |
| 3 | 2026-12-04 | `c3bd8db` | M1-03 (1) | Rust 92 tests exit 0 (browser-runtime 3→20); **real CfT 158.0.8127.107 live smoke ok**; Python 21, UI 2+build; strict PASS | Sandbox recycled again (restored from GitHub); CfT metadata has NO sha256 (audited live) → repo-pinned digest from real 208MB download; live smoke: launch→DevToolsActivePort→teardown→lease release |
| 4 | 2026-12-04 | M1-04 commit | M1-04 (1) | Rust 114 tests exit 0 (browser-runtime 20→42, all over real WS I/O vs mock CDP server); Python 21, UI 2+build; strict PASS | Sandbox recycled (restored from GitHub at 53a2b3e); ADR-014 gateway+multiplexer: lazy attachToTarget(flatten) session routing, scope-enforced capability tokens, bounded fan-out with immediate acks (Lagged(2) proven via Barrier) |
| 5 | 2026-12-05 | `7439cda` | M1-05 (2) | Rust 125 / Python 44 tests exit 0; ruff+clippy clean; UI 2+build; strict PASS; cross-language demo green (Rust server ↔ Python client full lifecycle) | Sandbox recycled (restored from GitHub at 689c7bf); browser-use 1.0.9 API pinned by reading venv source — Agent rejects duck-typed LLMs; token auth via 0600 file + SO_PEERCRED; byte golden vector locks both languages |
| 6 | 2026-12-05 | `5949805` | M1-06 (1) | Rust 136 / Python 47 tests exit 0; clippy/ruff clean; UI green; strict PASS | LM Studio v1 shape pinned from official docs (identifier `key`, loaded-instance ctx priority); Ollama vision via capabilities not projector_info; zero new runtime deps (tokio TcpStream probe client); non-loopback rejected before any network byte |
| 7 | 2026-12-05 | `3365acd` | M1-07 (6) | Rust 142 / Python 76 tests exit 0; clippy/ruff clean; UI green; strict PASS | use_vision=False is browser-use 1.0.9's native text-only seam (pinned source); judge failures become is_successful=null, never fake certainty; acquire_among blocks on the loaded candidate instead of loading a second VRAM model |
| 8 | 2026-12-05 | `aed86bf` | M1-08 (1) | Rust 153 / Python 83 tests exit 0; clippy/ruff clean; UI green; strict PASS | Migration 1's doc-comment overstated its SQL; two channels for keep_alive collide at Browser() construction (found by test, fixed by single-channel rule); age armor is opt-in via ArmoredWriter |
| 9 | 2026-12-05 | `38a6943` | M1-09 (1) | Rust 171 / Python 83 / UI 10 tests exit 0; clippy/ruff clean; UI gates green; strict PASS | Handoff protocol needs agent-yield-first; std::Mutex guards must be scoped in async tests (current_thread deadlock); tokio-tungstenite client needs a concurrent reader task |
| 10 | 2026-12-05 | `778fe98` | M1-10 (2) | Rust 176 / Python 83 / UI 18 tests exit 0; fmt/clippy/ruff clean; UI gates green; strict PASS | CI lesson: even `which(uv)` inside a handler breaks hermeticity (CI lacks uv) — every env fact must be injected; `ready` requires required-checks-ok (warn blocks); UI keeps vanilla TS (ADR-020) |
| 11 | 2026-12-05 | `m1-11-part1` | M1-11 (1) | ADR-021: task.push protocol both sides (Rust serve_with_tasks + Python next_task/serve loop, 2 new tests each) + attach pump (CdpGateway→ScreencastMultiplexer→ViewerState.frames, GatewayCdpSink Controller token, swap-in-able cdp sink). Rust 178 / Python 84 — exit 0; fmt/clippy clean | worker stays initiator (task.next avoids async-push races); ViewerState.cdp became RwLock<Arc<dyn CdpSink>> for post-router attach; fixture LLM must be grounded in recorded browser-use requests, not guessed |
| 12 | 2026-12-05 | `ebb5c6d` | M1-11 (2) | Rust 181 (+3: connect_page sessionId-free routing, discover_page_ws_url; gateway_probe PASS with real frames through attach chain); Python 85; fmt/clippy/ruff clean. Gate harness full 8 legs; legs 1-3,5-8 OK; leg 4 viewer-frame-through-axum remains (probe proves the chain; axum route drops it — debug data logged) | browser-wide WS + sessionId routing DOESN'T WORK on CfT 140+ headless (page sockets do); screencast binds BEFORE navigate; broadcast subscribers must exist BEFORE the paint; spawn_blocking for ALL reqwest::blocking/process calls inside tokio |
| 13 | 2026-12-05 | 358e9d4 | M1-11 (3) | GATE GREEN: 11/11 legs, 6/6 qualification caps, real frames through gateway→multiplexer→attach→axum WS; worker 2 runs (env + task.push, same runner, add_new_task) completed in 1 step each; profile restart persisted; zero orphans; loopback-only. Rust 182 / Python 85; fmt/clippy/ruff clean. Milestone 1 accepted → tag m1-verified | CfT 158 wire: screencastFrame params carry integer frame number as sessionId (frameId gone); ack {sessionId:<int>}; verified vs live /json/protocol. bye=queue-empty not close. Reproducer: LBAP_M1_GATE=1 cargo test -p acceptance |
| 14 | 2026-12-05 | 6ed31bc | M2-01 | Durable layer for Sessions (V4-identical status graph in core_domain::SessionState), Workspaces (nullable session_id = pre-run staging; provenance upload/staging/download; replacement-aware QuotaExceeded at write time; default 1 GiB), Session Message Queues (integer ids V4 parity; pull-only claim_next priority interrupt→steer→queue→confirmed; cancel-before-claim enforced by MessageStatus transitions; reorder = exact permutation of pending; interrupt supersedes older pending interrupts; needs_confirmation gate). Migration 4 + 3 stores + ADR-022 | Battery: Rust 203/0 (+21), Python 85, fmt/clippy -D warnings/ruff clean. Physical file IO + v4 routes land in M2-02 on these stores |
