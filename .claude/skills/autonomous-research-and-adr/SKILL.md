---
name: autonomous-research-and-adr
description: Perform autonomous technical research, evaluate trade-offs against LBAP v5.0 goals, make optimal engineering decisions without stalling, and record Architecture Decision Records (ADRs).
---

# Skill: Autonomous Research & ADR Decision Protocol

1. **Frame the Decision:** Check `.agent/memory/ARCHITECTURE_INVARIANTS.md` and `DECISION_LOG.md` first.
2. **Gather Primary Evidence (Never Guess):** Inspect installed package source (`.venv` / Cargo cache), vendored `docs/reference/browser-use-cloud-v4.openapi.json`, `.agent/memory/ENVIRONMENT.json`, or official docs/release notes; log facts in `.agent/memory/RESEARCH_NOTES.md`.
3. **Score 2–3 Options Against LBAP Goals:** Local-LLM reliability, Split-Sandbox/Egress security, upstream `browser-use` & Cloud V4 fidelity, cross-platform simplicity, and CI verifiability.
4. **Commit Decision & Keep Moving:** Pick the best logical option, create `docs/adr/NNNN-short-title.md` from `docs/adr/0000-adr-template.md`, append `.agent/memory/DECISION_LOG.md`, and implement immediately without asking trivial questions.
