# Session Handover Brief — LBAP v5.0 (GitHub + `chat.z.ai`)

> **Agent Rule:** Pull `origin main` and read this file FIRST on every turn; OVERWRITE it and push via `python3 scripts/git_sync.py` before ending EVERY turn.

## 1. Snapshot
- **Last Updated (UTC):** 2026-12-05 (Session 8 — M1-08 complete)
- **Active Branch / Commit:** `main` — see `PROGRESS.md` Session log for exact SHAs
- **Active Milestone:** Milestone 1 — Core Local Agent + Browser Infra + Local LLM Excellence
- **Next Atomic Task:** `M1-09` — Human-in-the-Loop Handoff & Live Viewer (PSD §3.3): WebSocket screencast streaming from the single CDP Multiplexer to the Web UI, CSS-coordinate mouse/keyboard/wheel/clipboard/IME handling, viewport lock during agent runs, exclusive control lease (core-domain leases already have the seam), timeout-safe in-run awaited handoff / checkpoint fallback, and "Open Native Chromium Window" fallback.
## 2. Immediate First Commands for Next Turn
```bash
git config core.filemode false
git pull --rebase origin main
python3 scripts/agent_status.py --strict
# env note: rustup stable is NOT persisted across sandbox resets — reinstall if missing:
curl -sSf https://sh.rustup.rs -o /tmp/rustup-init.sh && sh /tmp/rustup-init.sh -y --profile minimal
# pnpm (if missing): npm install -g pnpm@9
source "$HOME/.cargo/env" && cd lbap && cargo test --workspace   # expect 153 passing
# Check the Actions tab is green (web-ui job fixed via packageManager pin)
```

## 3. Key Context Carried Forward
- **M0 DONE + tagged `m0-verified`:** 7-crate workspace, `python/host_worker`, `ui/` shell, vendored Cloud V4 OpenAPI (SHA-256 `5f71836b…c4c27`), ADR-009/010/011.
- **M1-01 DONE:** `core-domain` entities + leases (`Session`, `BrowserLifecycle`, `Profile`/`ProfileLease`, `ViewerLease`/`InputLease`, `RunState` incl. `FromStr`) — see ADR log. GPU/VRAM slot scheduler lands with M1-07, teams/DAG with M3-06.
- **M1-08 DONE (ADR-018):** persistent profiles — storage migration 3 (`profiles` + `profile_sessions`), `ProfileManager` (clone-on-use, two-phase CAS commit w/ disk rollback, cache-strip, age-armored export/import w/ zip-slip refusal, delete-refusal, LocalChrome warning), worker `LBAP_SESSION_BROWSER_JSON` 3-key path-free allowlist. Layout: profiles/<id>/snapshots/vN + working/<id>/<session>.
- **M1-07 DONE (ADR-017):** reliability layer — `resolve_ctx_tokens` (spec ctx_tokens authoritative, env fallback, None→stock 240k); `slot_scheduler.rs` (per-(provider,model) semaphores, RAII permits, loaded-first `acquire_among` that blocks instead of pulling a second VRAM model); Text-Only DOM Mode via browser-use 1.0.9's native `use_vision=False` (`RunnerConfig.use_vision`, default False); `search_backends.py` (SearXNG JSON + DDG Lite, `configure_from_env` wired into serve_once); `judge.py` (JudgeVerdict, failures→uncertain null); `qualification.py` (9 capability fields, real HTTP probes, CLI).
- **M1-06 DONE (ADR-016):** `discovery.rs` — loopback-only probe client (tokio TcpStream, Connection: close, 5s timeouts, zero new runtime deps) + `discover(kind, base_url, bearer)` for all 7 kinds; LM Studio v1 REST shape pinned from official docs (identifier `key`; LOADED instance `config.context_length` wins over `max_context_length`); Ollama ctx via `<arch>.context_length` suffix + vision via capabilities; Unsloth refuses to probe without the vault bearer (header asserted on the wire); OpenAI-family maps `max_model_len` (absence tolerated); `validate_loopback_url` rejects non-loopback BEFORE any network byte; `Dialect` explicit (OpenAi|Anthropic; Unsloth defaults anthropic); `ResolvedModelSpec::to_worker_json` parity-tested against a REAL pydantic-ai build. `ProviderKind::parse`/`all_kinds` added (backward compatible).
- **M1-05 DONE (ADR-015):** authenticated session Unix socket end-to-end — Rust `SessionIpcServer` (0700 dir, 0600 one-time token file, SO_PEERCRED same-UID before any protocol byte, typed hello errors, one connection at a time) + `StorageSessionHandler` writing run rows/events through ONLY legal transitions (result setters separate; is_successful stays None for the judge); Python asyncio client (token via `LBAP_IPC_TOKEN_FD` or verified-0600 `LBAP_IPC_TOKEN_FILE`, never argv) + `AgentRunner` (telemetry-gated lazy import, one-Browser/one-Agent, lock-serialized sync `add_new_task`, web_search=False + local search tool, clamp, no timeout=) + `--serve` mode. **API pinned by reading installed 1.0.9 source: Agent rejects duck-typed LLMs — build pydantic-ai models via `host_worker/model_factory.py`.** Byte golden vector identical both languages; cross-language demo (`scripts/cross_language_ipc_demo.sh`) ran green. **Rust 125 / Python 44 tests.**
- **M1-04 DONE (ADR-014):** authenticated CDP gateway (loopback-only validated before I/O, monotonic-id correlation, lazy `Target.attachToTarget(flatten)` session routing — exactly one handshake reused), deny-by-default scopes (Viewer=`Input.insertText` only, Agent≠screencast trio, System in-process), opaque revocable capability tokens (never in Debug/Serialize) + `redact()`; multiplexer subscribes before `startScreencast`, fans out viewer(64)/recorder(128), immediate acks — `Lagged(2)` proven deterministically; everything tested over real WS I/O vs `cdp/mock.rs`. **114 Rust tests green** (browser-runtime 20→42).
- **M1-03 DONE (ADR-013):** pinned CfT `158.0.8127.107` linux64 (sha256 `6cd5523d…53f7` pinned in `browsers.lock.json` — Google publishes NO artifact hashes, audited live); installer (digest-verify-before-extract, exec-bit repair — pitfall #16 crashpad, cache re-hash + self-heal, unpinned-platform refusal); `supervisor.rs` process-group launch/TERM→KILL teardown/lease-after-verified-reap; `BrowserHandle.cdp_port/ws_path` ready for M1-04. **Real-Chromium live smoke PASSED** in sandbox (LBAP_CHROMIUM_PATH=/tmp/cft-smoke/chrome-linux64/chrome cargo test -p browser-runtime live_chromium). **92 Rust tests green** (browser-runtime 3→20).
- **M1-02 DONE (ADR-012):** `runs` table (migration 0002) with PSD §4 separated result fields + `UNIQUE (project_id, idempotency_key)`; `RunStore` atomic create-or-get / graph-checked transitions / independent result setters / ZDR purge (row+events+key); `ArtifactStore` XDG store (`LBAP_DATA_DIR` → `$XDG_DATA_HOME/lbap` → `~/.local/share/lbap`) with component validation, symlink refusal, canonical escape check, temp+rename atomicity. **75 Rust tests green** (storage 8→25).
- **`browser-use` is pinned `==1.0.9`** (`>=1.0.11` doesn't exist on PyPI — ADR-009); worker asserts the lock at startup.
- **CI: ALL FOUR JOBS GREEN** (verified run 47417513805 on `e01bebd`): rust-workspace, python-worker, web-ui, agent-hygiene all success. The web-ui failure chain was: missing `packageManager` → fixed, then action-setup runs at repo ROOT so `ui/package.json` is invisible → final fix = explicit `version: 9.15.9` input in `ci.yml` (pitfall #15).
- Toolchain facts: rustc 1.100.1; storage = `rusqlite` bundled (ADR-011); `rmcp 3.12.1`, `reqwest 0.13.5`, `tokio-tungstenite 0.30.0` verified for M2 (ADR-010).
- `chat.z.ai` sandbox resets between turns: rustup/pnpm installs do NOT persist; all source/locks do. Re-run gates before claiming anything passes. Use `set -o pipefail` for piped gate commands (pitfall #14).
- Never commit `tool-results/`, `target/`, `node_modules/`, `.venv/`, `__pycache__/`, or any token.

## 4. Open Risks / Watchlist
- CI: all 4 jobs green through M1-08 push (see PROGRESS session table). Sandbox resets need: rustup (background install), `npx pnpm@10 install --frozen-lockfile` for ui/, /tmp/.lbap_token + /tmp/git-askpass.sh rebuild. Discovery/qualification/search tests are loopback-HTTP only (in-process fixtures on 127.0.0.1:0) — hermetic. UI needs `npx pnpm@10 install --frozen-lockfile` after a sandbox reset. The cross-language demo script is local evidence, NOT in CI (uv + cargo build inside CI would break hermeticity). Live smoke still env-gated.
- `RunStore::transition` intentionally derives `is_done` from terminality only; judge/usage/result setters NEVER flip status (PSD §4) — keep that invariant when the M1-05 supervisor writes rows.
- `runs.session_id` has no FK yet (sessions table lands with the supervisor) — documented in ADR-012; add the FK when M1-05 introduces sessions.
- Sandbox has no GPU/Chromium/local-LLM server; M1-11's E2E must use the deterministic mock OpenAI-compatible HTTP server and honestly detect missing Chromium rather than faking results.
- Keep `lbap.ipc.v1` framing + clamp formula in lockstep across Rust (`agent-runtime`) and Python (`host_worker`) when M1-05 evolves the protocol.
- Provider-adapter milestones stay out of scope until their milestone (see PENDING.md).
