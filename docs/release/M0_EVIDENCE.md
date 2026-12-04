# Milestone 0 Verification Evidence — LBAP v5.0

**Gate:** M0-06 (Bootstrap, Research Verification & Skeleton)
**Date (UTC):** 2026-12-04
**Toolchain:** rustc/cargo 1.100.1 (stable), Python 3.12.16 + uv 0.13.12, Node 24.23.0 + pnpm 9.15.9, FFmpeg 7.1.5, git 2.47.3 — see `.agent/memory/ENVIRONMENT.json`.

## 1. Executed Gate Commands (all exit 0)

| Gate | Command | Result |
|---|---|---|
| Rust format | `cargo fmt --all -- --check` | PASS |
| Rust lint | `cargo clippy --workspace --all-targets -- -D warnings` | PASS (zero warnings) |
| Rust tests | `cargo test --workspace` | PASS — **48 tests** (core-domain 12, storage 8, browser-runtime 3, agent-runtime 13, policy-security 5, api-server 3, mcp-cli 4) |
| Python lint | `uv run --frozen ruff check .` | PASS |
| Python tests | `uv run --frozen pytest -v` | PASS — **21 tests** (clamp 4, ipc 8, telemetry 6, versions 3) |
| UI typecheck | `pnpm typecheck` | PASS |
| UI lint | `pnpm lint` | PASS |
| UI tests | `pnpm test` | PASS — **2 tests** |
| UI build | `pnpm build` | PASS (`ui/dist` emitted) |
| Hygiene | `python3 scripts/agent_status.py --strict` | PASS — 9 skills loaded, 0 stub findings |
| Secret scan | `python3 scripts/git_sync.py --check-only` | PASS |

## 2. Research Lock (M0-03)

- `browser-use==1.0.9` verified as the actual latest stable on PyPI (live query
  2026-12-04); the spec's assumed `>=1.0.11` does **not exist** upstream — see
  **ADR-009** for the honest-pin decision and re-verification plan.
- Exact upstream transitive pins locked via `python/uv.lock` (70 packages):
  `browser-harness 0.1.13`, `mcp 2.3.0`, `pillow 12.3.0`,
  `pydantic-ai-slim 2.66.0`, `pydantic 2.14.3`, `genai-prices 0.2.1`,
  `google-genai 2.34.0`, `idna 3.20`, `python-dotenv 1.2.4`, `uuid7 0.1.0`.
- The Python worker asserts these versions at startup
  (`host_worker/version_check.py`, tested by `tests/test_versions.py`).
- Rust crates verified on crates.io: axum 0.8.9, tokio 1.54.1, sqlx 0.9.1
  (deferred to M4 per ADR-011), rmcp 3.12.1 (deferred to M2-08 per ADR-010),
  reqwest 0.13.5, tokio-tungstenite 0.30.0 — recorded in
  `.agent/memory/RESEARCH_NOTES.md`.

## 3. Vendored Cloud V4 OpenAPI (M0-04)

- `docs/reference/browser-use-cloud-v4.openapi.json` — OpenAPI **3.1.0**,
  "Browser Use Public API v4", info.version `4.0.0`, **36 paths**, 304,214 bytes.
- **SHA-256:** `5f71836be641f3488deb7c3ff963ac2c5905bdeaa1f1f7eab8b1f5b35c084c27`
- Provenance + append-only re-verification ledger:
  `docs/reference/browser-use-cloud-v4.provenance.md`.

## 4. Workspace Skeleton (M0-05)

7 Rust crates compile and test clean (ADR-010/ADR-011 dependency baselines):

| Crate | M0 content (real, tested — zero stubs) |
|---|---|
| `core-domain` | UUIDv7 `LbapId`, Run state machine (full PSD §4 graph, legal/terminal/crash semantics), `DomainError` taxonomy, durable `EventEnvelope` |
| `storage` | rusqlite (bundled) WAL engine with `secure_delete`/`synchronous=FULL` PRAGMAs, embedded migrations, gapless monotonic `run_events` event store, ZDR purge (`secure_delete` + `wal_checkpoint(TRUNCATE)` + `VACUUM`) |
| `browser-runtime` | Profile cache-stripping (`Cache/`, `Code Cache/`, `GPUCache/`, `GrShaderCache/`, `ShaderCache/`, `GraphiteDawnCache/`, `Service Worker/CacheStorage/`, `Crashpad/`) with symlink-escape protection |
| `agent-runtime` | `lbap.ipc.v1` length-prefixed JSON framing (Rust↔Python interop tested), PSD context-clamp formula `int(ctx_tokens*3.0*0.72)`, local-LLM provider registry (LM Studio/Ollama/Unsloth endpoints + default ports) |
| `policy-security` | Egress address classification (loopback/RFC1918/CGNAT/link-local/metadata/multicast/unspecified/IPv4-mapped/doc/ULA) + telemetry deny list (PostHog, Browser Use) |
| `api-server` | Loopback-only axum server: `/healthz`, `/api/v1/meta` (reports `cloud_fallback: false`) |
| `mcp-cli` | `lbap` CLI (`status`/`version`, JSON out) + dual-era MCP constants (`2026-07-28`, `2025-11-25`) with negotiation tests |

Plus `python/host_worker` (telemetry kill-switch, cloud-key guard, clamp, IPC, version assertions, `--self-check`) and `ui/` (typed `/api/v1` client + vitest).

## 5. Honest Deviations & Notes

1. **`browser-use` pin is 1.0.9, not 1.0.11** — the latter does not exist on
   PyPI (ADR-009). All references to `>=1.0.11` are tracked for re-verification
   when upstream ships it.
2. **UI ships as a thin typed shell** (vanilla TS + Vite); the full React
   Control Plane (Setup Wizard, Runs, Live Viewer…) lands with M1-10 as planned.
3. **No local LLM server / GPU / Chromium in this sandbox** — ENVIRONMENT.json
   records all four LLM ports closed; CI tests therefore use deterministic
   fixtures only (per HANDOVER watchlist).
4. Sandbox lacked Rust & pnpm at turn start; both were installed (rustup
   stable 1.100.1, pnpm 9.15.9) before gates ran.

## 6. Milestone 0 Gate Verdict

**PASSED** — all M0-01…M0-06 tasks verified with exit-0 evidence, tagged
`m0-verified` and pushed to `origin main`.
