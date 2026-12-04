# Session Handover Brief — LBAP v5.0 (GitHub + `chat.z.ai`)

> **Agent Rule:** Pull `origin main` and read this file FIRST on every turn; OVERWRITE it and push via `python3 scripts/git_sync.py` before ending EVERY turn.

## 1. Snapshot
- **Last Updated (UTC):** 2026-12-05 (Initial GitHub Starter Repo)
- **Active Branch / Commit:** `main` (initial starter commit)
- **Active Milestone:** Milestone 0
- **Next Atomic Task:** `M0-01` & `M0-02` — Verify specs in `docs/specs/`, run `python3 scripts/bootstrap_workspace.py`, then proceed immediately into `M0-03` (pin `browser-use >= 1.0.11`) and `M0-04` (vendor Cloud V4 OpenAPI JSON).

## 2. Immediate First Commands for Next Turn
```bash
git config core.filemode false
git pull --rebase origin main
python3 scripts/agent_status.py --strict
python3 scripts/bootstrap_workspace.py
```

## 3. Key Context Carried Forward
- All specs (`docs/specs/Local_Browser_Agent_Platform_PRD_v5.md` and `PSD_v5.md`), 9 skills, memory files, state files, and CI workflows are already committed in this starter repo.
- Remember `chat.z.ai`'s sandbox resets between turns: NEVER end a turn with uncommitted or unpushed work, and NEVER commit `tool-results/` or any GitHub PAT.

## 4. Open Risks / Watchlist
- Verify inside `chat.z.ai`'s Linux sandbox whether Rust (`cargo`), Python 3.12 (`uv`), Node (`pnpm`), Chromium, and FFmpeg are preinstalled or need automated installation during M0.
- Always build a deterministic local mock OpenAI-compatible HTTP server for CI tests so tests pass inside `chat.z.ai` and GitHub Actions even without a local GPU running LM Studio/Ollama.
