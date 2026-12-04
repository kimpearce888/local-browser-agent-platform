---
name: browser-use-engine-integration
description: Integrate pinned upstream Python browser-use (>=1.0.11) and browser-harness cleanly under Rust supervision without rewriting the agent loop or leaking cloud calls.
---

# Skill: Upstream Browser Use Engine Integration

1. **Exact Pinning:** Lock `browser-use` (`>=1.0.11`) and transitive deps in `python/uv.lock`; assert versions at worker startup.
2. **Telemetry Kill Switch:** Set `os.environ["ANONYMIZED_TELEMETRY"] = "false"` and disable Browser Harness telemetry BEFORE importing `browser_use`; leave `BROWSER_USE_API_KEY` unset by default.
3. **Always `Browser(cdp_url=...)`:** Rust owns Chromium; Python connects only via authenticated local CDP URL.
4. **One Agent, One Browser:** Enforce single-owner concurrency in Rust; use `agent.add_new_task()` for sequential follow-ups; never call removed 0.x methods (`pause`, `resume`, `BrowserProfile`, `BrowserSession`, history replay).
5. **Local Replacements:** Keep `web_search=False` and wire a local search tool (SearXNG/DuckDuckGo) into `Tools`; when an independent judge model is selected, pass `judge=False` and run a separate post-run judge step.
6. **Native Skills:** Mount `SKILL.md` metadata and workspace `agent_helpers.py` natively.
7. **IPC Discipline:** Communicate with Rust over `lbap.ipc.v1` Unix socket; Python never touches SQLite, vault files, or Chromium profile dirs.
