# Milestone 7 Evidence — v1.0 Gate (2026-12-09)

Every M7 task is `[x]` in `.agent/state/TODO.md`, verified by real
executions recorded here. HEAD at gate: `22bd116` + this commit.

## Task evidence

| Task | Commit | Real verification |
|---|---|---|
| M7-01 real worker wiring (ADR-057) | `d682727`+`05d4b1a` | e2e leg 1: `POST /api/v4/runs` → real CfT Chromium + uv host_worker → completed, 0 orphan processes |
| M7-02 judge + HAR (ADR-058) | `1a45b85`+`e7f1c9c` | e2e leg 2: worker REPL navigates → 18–21 real Network entries → redacted HAR 1.2 artifact + judge recorded |
| M7-03 MP4 recorder (ADR-059) | `a8a7881` | unit: ffmpeg+ffprobe verified; e2e: h264 recording.mp4 3.5–5.4 s per run |
| M7-04 proxy providers + chain (ADR-060) | `b2e9105` | unit 4-0; e2e leg 3: 690,165 real bytes through the authenticated chain, health 17–30 ms, live rotation |
| M7-05 MV3 extensions | `937436b`→`4d24dac` | unit 4-0; e2e leg 4: real chrome cmdline carries `--load-extension` + flags, upload/enable/delete |
| M7-06 OAuth2+PKCE + webhooks (ADR-061) | `e7aefde` | unit 6-0 (RFC 7636 + RFC 4231 vectors); e2e leg 5: full OAuth flow vs mock IdP (connected → refresh rotated → wrong-state 400 → disconnect+revoke vault wiped) + HMAC-verified webhook deliveries + backoff ledger + chat bridge |
| M7-07 stealth backend (ADR-062) | `4b982c0` | unit 7-0; e2e: `/api/v4/stealth` honest descriptor (stock, no-stealth-patches, not-a-fork note) |
| M7-08 UI control plane (ADR-063) | `22bd116` | tsc + eslint + vite build clean (0 placeholders); e2e: `/` serves the built UI, SPA fallback, honest 404s |
| M7-09 gate | this commit | see below |

## Gate battery (2026-12-09, rust 1.100.1)

- `cargo fmt --all -- --check` → clean
- `cargo clippy --workspace --all-targets -- -D warnings` → **0 errors**
- `cargo test --workspace -j 2` → **541 passed, 0 failed, 1 ignored** (41 suites)
- `cargo test -p browser-runtime --features test-mock` → 2 passed
- `cargo test -p api-server --test runner_e2e` (LBAP_M7_GATE=1, real Chromium) → **1 passed** (6 legs)
- `python3 scripts/sdk_compat_harness.py` vs `browser-use-sdk==3.12.1` → **49 PASS, 2 EXPECTED-FAIL, 0 FAIL**
- UI: `pnpm typecheck` + `pnpm lint` + `pnpm build` → clean
- CI: every gate job green on the tag commit (Python worker lint/tests, Web typecheck/build, PostgreSQL+S3 storage backends, zero-stub gate, Rust battery)

## TRACEABILITY

`.agent/state/TRACEABILITY.json`: **21/21 requirements `verified`** with
exact test names extracted from the battery run output (e.g.
`api_server::m7_real_worker_run_completes_and_cancels`,
`browser_runtime::cdp::capability::agent_cannot_touch_multiplexer_owned_screencast`,
`policy_security::chain::*`, `secrets_vault::*`, `storage::zdr_forensics::*`).

## Metadata

`ServerMeta.milestone` → **`v1.0`** (asserted by `api_server::lib::meta_json_…`).
