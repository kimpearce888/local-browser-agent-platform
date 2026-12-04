# Session Handover Brief — LBAP v5.0 (GitHub + `chat.z.ai`)

> **Agent Rule:** Pull `origin main` and read this file FIRST on every turn; OVERWRITE it and push via `python3 scripts/git_sync.py` before ending EVERY turn.

## 1. Snapshot
- **Last Updated (UTC):** 2026-12-04 (Session 1 — Milestone 0 completed)
- **Active Branch / Commit:** `main` (M0 bulk commit + `m0-verified` tag; exact SHA in the Session-1 row of `PROGRESS.md`)
- **Active Milestone:** Milestone 1 — Core Local Agent + Browser Infra + Local LLM Excellence
- **Next Atomic Task:** `M1-01` — extend `crates/core-domain` with the full entity set (Session, Browser, ProfileLease, HumanLease entities), then `M1-02` storage expansion (workspaces/artifact store, idempotency keys).

## 2. Immediate First Commands for Next Turn
```bash
git config core.filemode false
git pull --rebase origin main
python3 scripts/agent_status.py --strict
# env note: rustup stable is NOT persisted across sandbox resets — reinstall:
curl -sSf https://sh.rustup.rs -o /tmp/rustup-init.sh && sh /tmp/rustup-init.sh -y --profile minimal
# pnpm (if missing): npm install -g pnpm@9
source "$HOME/.cargo/env" && cd lbap && cargo test --workspace   # warm-check the 48 passing tests
```

## 3. Key Context Carried Forward
- **M0 is DONE and tagged `m0-verified`:** 7-crate Rust workspace (48 tests green), `python/host_worker` (21 tests green, telemetry kill-switch + lock assertions), `ui/` shell (2 tests), vendored Cloud V4 OpenAPI (SHA-256 `5f71836b…c4c27` in `docs/reference/`), ADR-009/010/011 in `docs/adr/`.
- **`browser-use` is pinned `==1.0.9`** — the spec's `>=1.0.11` does not exist on PyPI (verified 2026-12-04, ADR-009). Re-verify + bump when upstream ships it; worker startup asserts the lock (`host_worker/version_check.py`).
- Toolchain facts: rustc 1.100.1 works with all chosen crates; storage uses `rusqlite` bundled (ADR-011); `rmcp 3.12.1` + `reqwest 0.13.5` + `tokio-tungstenite 0.30.0` verified for M2 adoption (ADR-010).
- `chat.z.ai` sandbox resets between turns: rustup/pnpm installs do NOT persist; uv.lock, Cargo.lock and all source do (they're pushed). ALWAYS re-run the full gates before claiming anything passes.
- Never commit `tool-results/`, `target/`, `node_modules/`, `.venv/`, `__pycache__/`, or any token. Push via `python3 scripts/git_sync.py --message "<type(scope): summary>"` only.

## 4. Open Risks / Watchlist
- **CI runs GitHub Actions on every push** — check the Actions tab on next turn; if `rust-workspace` fails there (e.g. toolchain/lockfile drift), fix before M1 work.
- Sandbox has no GPU/Chromium/local-LLM server; M1-11's end-to-end test must build on the deterministic mock OpenAI-compatible HTTP server + (for browser flows) detect honestly when no Chromium is available rather than faking results.
- `max_context_chars` clamp + IPC framing are already dual-tested on both sides of the Rust/Python boundary — keep them in lockstep when M1-05 evolves the protocol.
- Enterprise/blocked-provider adapters stay out of scope until their milestones (see PENDING.md).
