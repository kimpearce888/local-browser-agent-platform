# Session Handover Brief — LBAP v5.0 (GitHub + `chat.z.ai`)

> **Agent Rule:** Pull `origin main` and read this file FIRST on every turn; OVERWRITE it and push via `python3 scripts/git_sync.py` before ending EVERY turn.

## 1. Snapshot
- **Last Updated (UTC):** 2026-12-04 (Session 4 — M1-04 complete)
- **Active Branch / Commit:** `main` — see `PROGRESS.md` Session log for exact SHAs
- **Active Milestone:** Milestone 1 — Core Local Agent + Browser Infra + Local LLM Excellence
- **Next Atomic Task:** `M1-05` — `agent-runtime` Rust<->Python Unix-socket IPC (`lbap.ipc.v1`, inherited FD / protected socket auth) and Python `host_worker` wrapping pinned `browser-use ==1.0.9` via `Browser(cdp_url=...)`, disabling telemetry before import, enforcing one-Agent-one-Browser and sequential `add_new_task()`. Keep the framing + clamp formula in lockstep across Rust and Python (see watchlist); supervisor must write run rows (PSD §4 invariants from ADR-012: result setters never flip status).

## 2. Immediate First Commands for Next Turn
```bash
git config core.filemode false
git pull --rebase origin main
python3 scripts/agent_status.py --strict
# env note: rustup stable is NOT persisted across sandbox resets — reinstall if missing:
curl -sSf https://sh.rustup.rs -o /tmp/rustup-init.sh && sh /tmp/rustup-init.sh -y --profile minimal
# pnpm (if missing): npm install -g pnpm@9
source "$HOME/.cargo/env" && cd lbap && cargo test --workspace   # expect 114 passing
# Check the Actions tab is green (web-ui job fixed via packageManager pin)
```

## 3. Key Context Carried Forward
- **M0 DONE + tagged `m0-verified`:** 7-crate workspace, `python/host_worker`, `ui/` shell, vendored Cloud V4 OpenAPI (SHA-256 `5f71836b…c4c27`), ADR-009/010/011.
- **M1-01 DONE:** `core-domain` entities + leases (`Session`, `BrowserLifecycle`, `Profile`/`ProfileLease`, `ViewerLease`/`InputLease`, `RunState` incl. `FromStr`) — see ADR log. GPU/VRAM slot scheduler lands with M1-07, teams/DAG with M3-06.
- **M1-04 DONE (ADR-014):** authenticated CDP gateway (loopback-only validated before I/O, monotonic-id correlation, lazy `Target.attachToTarget(flatten)` session routing — exactly one handshake reused), deny-by-default scopes (Viewer=`Input.insertText` only, Agent≠screencast trio, System in-process), opaque revocable capability tokens (never in Debug/Serialize) + `redact()`; multiplexer subscribes before `startScreencast`, fans out viewer(64)/recorder(128), immediate acks — `Lagged(2)` proven deterministically; everything tested over real WS I/O vs `cdp/mock.rs`. **114 Rust tests green** (browser-runtime 20→42).
- **M1-03 DONE (ADR-013):** pinned CfT `158.0.8127.107` linux64 (sha256 `6cd5523d…53f7` pinned in `browsers.lock.json` — Google publishes NO artifact hashes, audited live); installer (digest-verify-before-extract, exec-bit repair — pitfall #16 crashpad, cache re-hash + self-heal, unpinned-platform refusal); `supervisor.rs` process-group launch/TERM→KILL teardown/lease-after-verified-reap; `BrowserHandle.cdp_port/ws_path` ready for M1-04. **Real-Chromium live smoke PASSED** in sandbox (LBAP_CHROMIUM_PATH=/tmp/cft-smoke/chrome-linux64/chrome cargo test -p browser-runtime live_chromium). **92 Rust tests green** (browser-runtime 3→20).
- **M1-02 DONE (ADR-012):** `runs` table (migration 0002) with PSD §4 separated result fields + `UNIQUE (project_id, idempotency_key)`; `RunStore` atomic create-or-get / graph-checked transitions / independent result setters / ZDR purge (row+events+key); `ArtifactStore` XDG store (`LBAP_DATA_DIR` → `$XDG_DATA_HOME/lbap` → `~/.local/share/lbap`) with component validation, symlink refusal, canonical escape check, temp+rename atomicity. **75 Rust tests green** (storage 8→25).
- **`browser-use` is pinned `==1.0.9`** (`>=1.0.11` doesn't exist on PyPI — ADR-009); worker asserts the lock at startup.
- **CI: ALL FOUR JOBS GREEN** (verified run 47417513805 on `e01bebd`): rust-workspace, python-worker, web-ui, agent-hygiene all success. The web-ui failure chain was: missing `packageManager` → fixed, then action-setup runs at repo ROOT so `ui/package.json` is invisible → final fix = explicit `version: 9.15.9` input in `ci.yml` (pitfall #15).
- Toolchain facts: rustc 1.100.1; storage = `rusqlite` bundled (ADR-011); `rmcp 3.12.1`, `reqwest 0.13.5`, `tokio-tungstenite 0.30.0` verified for M2 (ADR-010).
- `chat.z.ai` sandbox resets between turns: rustup/pnpm installs do NOT persist; all source/locks do. Re-run gates before claiming anything passes. Use `set -o pipefail` for piped gate commands (pitfall #14).
- Never commit `tool-results/`, `target/`, `node_modules/`, `.venv/`, `__pycache__/`, or any token.

## 4. Open Risks / Watchlist
- CI: all 4 jobs green on `c3bd8db` (M1-03); M1-04 push re-checks (rust-workspace carries 114 tests). CDP tests are WS-loopback only — hermetic. Live smoke still env-gated.
- `RunStore::transition` intentionally derives `is_done` from terminality only; judge/usage/result setters NEVER flip status (PSD §4) — keep that invariant when the M1-05 supervisor writes rows.
- `runs.session_id` has no FK yet (sessions table lands with the supervisor) — documented in ADR-012; add the FK when M1-05 introduces sessions.
- Sandbox has no GPU/Chromium/local-LLM server; M1-11's E2E must use the deterministic mock OpenAI-compatible HTTP server and honestly detect missing Chromium rather than faking results.
- Keep `lbap.ipc.v1` framing + clamp formula in lockstep across Rust (`agent-runtime`) and Python (`host_worker`) when M1-05 evolves the protocol.
- Provider-adapter milestones stay out of scope until their milestone (see PENDING.md).
