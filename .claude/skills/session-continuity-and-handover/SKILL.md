---
name: session-continuity-and-handover
description: Maintain synchronized TODO, PROGRESS, COMPLETED, PENDING, MEMORY, and HANDOVER files across ephemeral chat.z.ai turns and push cleanly to GitHub.
---

# Skill: Session Continuity & Handover Protocol

Before finishing ANY atomic task or ending ANY `chat.z.ai` turn:
1. Update `.agent/state/TODO.md`, `COMPLETED.md`, `PENDING.md`, `TRACEABILITY.json`, and `PROGRESS.md`.
2. Update `.agent/memory/` (`DECISION_LOG.md`, `RESEARCH_NOTES.md`, `PITFALLS_AND_FIXES.md`) with any new facts/fixes.
3. Overwrite `.agent/state/HANDOVER.md` with the exact commit SHA, branch, next atomic task ID, and first commands for the next turn.
4. Push everything cleanly via `python3 scripts/git_sync.py --message "<conventional commit>"`.
