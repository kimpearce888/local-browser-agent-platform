# CLAUDE.md — Project Agent Entrypoint

This repository uses `AGENTS.md` as its universal constitution. Read `AGENTS.md` completely at the start of every session.

## Startup Sequence
1. Sync with GitHub (`git pull --rebase origin main`).
2. Read `AGENTS.md`, `.agent/state/HANDOVER.md`, `.agent/state/PROGRESS.md`, and `.agent/memory/ARCHITECTURE_INVARIANTS.md`.
3. Run `python3 scripts/agent_status.py`.
4. Load the matching playbook(s) from `.claude/skills/<name>/SKILL.md` before coding.
5. Push every verified atomic checkpoint to GitHub using `python3 scripts/git_sync.py`.
