# Local Browser Agent Platform (LBAP v5.0)

**A 100% free, open-source, local-LLM-first replacement for Browser Use Cloud** — built for **LM Studio, Unsloth Studio, Ollama, llama.cpp, vLLM, and SGLang**, with authentic Browser Use Cloud V4 Agent + Browser Infrastructure parity.

## Quick Start for Autonomous Build via `chat.z.ai` + GitHub

1. **Create a fresh GitHub repository** (empty, e.g. `https://github.com/<you>/local-browser-agent-platform`).
2. **Push this starter kit to `main`** (or let `chat.z.ai` push it on Turn 1):
   ```bash
   git init -b main
   git add .
   git commit -m "chore: initialize LBAP v5.0 specs, skills, memory, and GitHub autonomous handover kit"
   git remote add origin https://github.com/<you>/local-browser-agent-platform.git
   git push -u origin main
   ```
3. **Create a fine-grained GitHub Personal Access Token (PAT)** scoped **only** to this repository with `Contents: Read & write`, `Workflows: Read & write`, and `Metadata: Read`.
4. **Open `chat.z.ai` (Agent Mode)** and paste the kickoff prompt from **`START_PROMPT_CHAT_Z_AI.md`** (filling in your repo URL and PAT).

## Repository Map

| Path | Role |
|---|---|
| `AGENTS.md` / `CLAUDE.md` | Binding autonomous engineering constitution & invariants |
| `START_PROMPT_CHAT_Z_AI.md` | Ready-to-paste first prompt & turn-continuation prompt for `chat.z.ai` |
| `docs/specs/Local_Browser_Agent_Platform_PRD_v5.md` | Full Product Requirements Document (v5.0) |
| `docs/specs/Local_Browser_Agent_Platform_PSD_v5.md` | Full Product Specification Document (v5.0) |
| `.agent/state/` | Live `TODO.md`, `PROGRESS.md`, `COMPLETED.md`, `PENDING.md`, `HANDOVER.md`, `TRACEABILITY.json` |
| `.agent/memory/` | Durable `MEMORY.md`, `ARCHITECTURE_INVARIANTS.md`, `DECISION_LOG.md`, `RESEARCH_NOTES.md`, `PITFALLS_AND_FIXES.md` |
| `.claude/skills/` | 9 specialized playbooks (including `github-autonomous-workflow`) |
| `.github/workflows/ci.yml` | Automated GitHub Actions verification (state/stub gate + Rust/Python/UI CI) |
| `scripts/bootstrap_workspace.py` | Probes host toolchain/GPU/sandbox into `.agent/memory/ENVIRONMENT.json` |
| `scripts/agent_status.py` | Strict zero-stub & traceability gate |
| `scripts/git_sync.py` | Safe GitHub sync helper (secret scanner + status gate + rebase + push) |
