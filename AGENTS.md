# AGENTS.md — Autonomous Engineering Constitution for LBAP v5.0

This file governs every AI coding agent working in this repository (`chat.z.ai` Agent Mode, ZCode, Claude Code, Codex CLI, OpenHands, Cursor, Windsurf, Cline). It is binding alongside `docs/specs/Local_Browser_Agent_Platform_PRD_v5.md` and `docs/specs/Local_Browser_Agent_Platform_PSD_v5.md`.

## 1. Mission & North Star

Build **Local Browser Agent Platform (LBAP v5.0)**: a 100% free, open-source, **local-LLM-first** (LM Studio, Unsloth Studio, Ollama, llama.cpp, vLLM, SGLang) desktop and self-hosted replacement for `https://cloud.browser-use.com/`, delivering complete Agent + Browser Infrastructure parity without vendor accounts, vendor telemetry, usage billing, or artificial concurrency tiers.

## 2. GitHub-First Persistence Law (Critical for `chat.z.ai` & Cloud Agents)

1. **GitHub (`origin main`) is the single source of truth.** Never rely on ephemeral sandbox disk state surviving between user turns.
2. **Start of every turn:** Verify `git status`, run `git config core.filemode false`, and `git pull --rebase origin main` before touching files.
3. **End of every atomic task & turn:** Update `.agent/state/*` and `.agent/memory/*`, then run `python3 scripts/git_sync.py --message "<type(scope): summary>"` to scan for secret leaks, run `scripts/agent_status.py --strict`, commit, and push to GitHub.
4. **Never commit secrets or sandbox junk:** Never commit PATs, API keys, `.env`, `tool-results/`, `target/`, `node_modules/`, `.venv/`, or `__pycache__/`. Never print tokens in logs, commit messages, or markdown files.
5. **Milestone tags:** When a Milestone Gate (M0–M4) passes with real test evidence, tag it (`m0-verified`, `m1-verified`, etc.) and push tags to GitHub.

## 3. Mandatory Operating Loop

1. **Hydrate Context:** Sync with `origin main`, then read `.agent/state/HANDOVER.md`, `PROGRESS.md`, `TODO.md`, and `.agent/memory/MEMORY.md`.
2. **Select One Atomic Task:** Pick the highest-priority unblocked task in the active milestone from `TODO.md`. Never skip a Milestone Gate.
3. **Consult Relevant Skill(s):** Read the applicable playbook(s) in `.claude/skills/*/SKILL.md` before coding.
4. **Research Before Guessing:** Verify upstream packages, OpenAPI fields, crate versions, and local-LLM endpoints directly and log findings in `.agent/memory/RESEARCH_NOTES.md`.
5. **Decide Autonomously & Record ADRs:** Follow `.claude/skills/autonomous-research-and-adr/SKILL.md`: analyze trade-offs against LBAP goals, select the optimal engineering choice, write `docs/adr/NNNN-*.md`, append `.agent/memory/DECISION_LOG.md`, and proceed without stalling.
6. **Implement Cleanly:** Respect the 8-crate Rust workspace + isolated Python worker + Web Control Plane architecture. Zero stubs, zero fake mocks, zero hidden cloud fallbacks.
7. **Verify with Real Commands:** Run build/lint/test suites and `python3 scripts/agent_status.py --strict`. Never claim a test passed without actually running it and seeing exit code `0`.
8. **Checkpoint & Push to GitHub:** Update `TODO.md`, `PROGRESS.md`, `COMPLETED.md`, `PENDING.md`, `TRACEABILITY.json`, `PITFALLS_AND_FIXES.md`, and `HANDOVER.md`, then run `python3 scripts/git_sync.py`.

## 4. Hard Non-Negotiable Architecture Invariants

Full details live in `.agent/memory/ARCHITECTURE_INVARIANTS.md`:
1. **Upstream Engine Fidelity:** Pinned upstream Python `browser-use` (`>=1.0.11`, exact lockfile). No Rust rewrite of the agent loop; no removed 0.x methods.
2. **Rust Owns Chromium:** Rust spawns/supervises/kills Chromium process trees and ALWAYS passes an authenticated local `Browser(cdp_url=...)` to Python.
3. **Single CDP Multiplexer:** One Rust multiplexer owns `Page.startScreencast` and target subscriptions per browser session, fanning out to Live Viewer, Wall-Clock-Paced MP4 Recorder, HAR Collector, and scoped secondary observers.
4. **Split Sandbox Boundary:** Chromium and the Python REPL worker run in separate isolation boundaries. Python NEVER has filesystem access to Chromium's profile directory or host keyrings.
5. **Split-Plane Egress Proxy:** Default Restricted mode blocks loopback/RFC1918/link-local/metadata/PostHog/Browser Use telemetry & feedback endpoints, while bridging ONLY configured inference routes to the user's local LLM server.
6. **Local-LLM-First Engineering:** Auto-clamp `max_context_chars` from LM Studio/Ollama/Unsloth metadata, GPU/VRAM slot scheduler, non-VLM text-only DOM mode, local search tool replacing billed `web_search=True`, and independent post-run completion judge pipeline.
7. **Zero Silent Cloud / Zero Telemetry:** `ANONYMIZED_TELEMETRY=false` before importing `browser_use`, Browser Harness telemetry disabled, `BROWSER_USE_API_KEY` unset by default, egress firewall blocking telemetry/feedback hosts.
8. **Honest External Boundaries:** Proprietary external services (residential proxies, commercial stealth Chromium, CAPTCHA solvers, 1Password, Evervault, Stripe Link, Agentcard) are clean, tested provider adapters—never falsely bundled.
9. **Lean 8-Crate Workspace + 4 Shippable Milestones:** `core-domain`, `storage`, `browser-runtime`, `agent-runtime`, `policy-security`, `api-server`, `mcp-cli`, plus `ui/` and `python/host-worker`.

## 5. Skills Directory

- `.claude/skills/github-autonomous-workflow/SKILL.md`
- `.claude/skills/autonomous-research-and-adr/SKILL.md`
- `.claude/skills/browser-use-engine-integration/SKILL.md`
- `.claude/skills/local-llm-provider-engineering/SKILL.md`
- `.claude/skills/chromium-cdp-multiplexer-and-viewer/SKILL.md`
- `.claude/skills/split-sandbox-and-egress-security/SKILL.md`
- `.claude/skills/cloud-v4-api-and-mcp-parity/SKILL.md`
- `.claude/skills/verification-and-zero-stub-gate/SKILL.md`
- `.claude/skills/session-continuity-and-handover/SKILL.md`
