# Live Research & Upstream Baseline Notes — LBAP v5.0

## Pre-Seeded Baseline (Audit Date: 2026-12-05 — Re-Verify in M0-03 & M0-04)

### Upstream Browser Use Ecosystem
- `browser-use` `1.0.11` (released Dec 2, 2026) updated `browser-harness` to `0.1.14` (CAPTCHA events in CLI/MCP, renamed `--mcp` to `browser_exec`); `browser-harness` reached `0.1.16`. **Action in M0-03:** verify latest stable `1.0.x` and lock exact `uv.lock`.
- `browser-use 1.0` uses a persistent Python REPL tool + `cdp(...)` / `browser-harness` helpers on Pydantic AI.
- Removed 0.x APIs (NEVER call): `Agent.pause()`, `Agent.resume()`, `BrowserProfile`, `BrowserSession`, `window_size`/`viewport`/`user_agent` kwargs on `Browser(...)`, history replay, step callbacks.
- `web_search=True` calls Browser Use's billed hosted search -> keep `False` locally and register a local search tool.
- `judge=True` reuses the agent's own LLM -> for independent judge model, set `judge=False` and run a separate post-run judge step.
- `ANONYMIZED_TELEMETRY=false` must be set BEFORE `import browser_use`, AND `browser_use.feedback()` still phones home unless blocked by the egress proxy.

### Local Inference Servers
- **LM Studio (0.4+):** Management `/api/v1/models`, `/api/v1/models/load`, `/unload`; tool-calling inference `/v1/chat/completions`, `/v1/responses`, `/v1/messages` (NOT `/api/v1/chat`). Default port `1234`.
- **Unsloth Studio:** `llama-server` on `127.0.0.1:8000` or `8888`, mandatory `Authorization: Bearer sk-unsloth-...`, OpenAI & Anthropic dialects.
- **Ollama:** `/api/tags`, `/api/show` (`num_ctx`, capabilities), OpenAI-compat `/v1/chat/completions`. Default port `11434`.

### Cloud V4 & MCP
- OpenAPI 3.1 schema: `https://docs.browser-use.com/cloud/openapi/v4.json` (`X-Browser-Use-API-Key`), includes `allowResizing`, `pdfRendererEnabled`, MP4 `recordingUrl`.
- Native skills: `SKILL.md` + `agent_helpers.py`.
- Rust MCP SDK: `rmcp` (`>=3.8.0` supports `2026-07-28` stateless core + `server/discover` + MRTR; maintain `2025-11-25` legacy handshake/SSE compat).

---

## M0 Live Verification Log (Populate in M0-03 / M0-04)
- **Pinned `browser-use` version:** _TBD in M0-03_
- **Pinned `browser-harness` version:** _TBD in M0-03_
- **Pinned `rmcp` version:** _TBD in M0-03_
- **Cloud V4 OpenAPI SHA-256:** _TBD in M0-04_
- **Chromium for Testing version & SHA-256:** _TBD in M1-03_
