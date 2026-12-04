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

## M0 Live Verification Log (Verified 2026-12-04, sandbox probes + live registries)

- **Pinned `browser-use` version:** `1.0.9` — actual latest stable on PyPI (sdist uploaded 2026-11-26T23:16:51Z). **`1.0.11` does NOT exist on PyPI** despite pre-seeded notes; spec `>=1.0.11` interpreted as "verified latest stable 1.0.x" per ADR-009. Re-verify and bump when upstream ships >=1.0.11.
- **Transitive lock (pinned exactly upstream by browser-use 1.0.9):** `browser-harness==0.1.13`, `genai-prices==0.2.1`, `google-genai==2.34.0`, `idna==3.20`, `mcp==2.3.0`, `pillow==12.3.0`, `pydantic-ai-slim[anthropic,google,openai]==2.66.0`, `pydantic==2.14.3`, `python-dotenv==1.2.4`, `uuid7==0.1.0`. Requires Python `>=3.11,<4.0`.
- **Registry maxima (context, NOT adopted where upstream pins exact):** `browser-harness 0.1.15`, `pydantic-ai 2.78.0`, `mcp 2.3.0`, `pillow 13.0.0`.
- **Cloud V4 OpenAPI SHA-256:** `5f71836be641f3488deb7c3ff963ac2c5905bdeaa1f1f7eab8b1f5b35c084c27` (fetched 2026-12-04T19:57:00Z, OpenAPI 3.1.0, "Browser Use Public API v4" info.version 4.0.0, 36 paths, 304214 bytes; provenance in `docs/reference/browser-use-cloud-v4.provenance.md`).
- **Rust crates verified on crates.io (2026-12-04):** axum 0.8.9, tokio 1.54.1, sqlx 0.9.1 (min rustc 1.94), rmcp 3.12.1 (supports 2026-07-28 stateless core + legacy; adopt in M2), reqwest 0.13.5, serde 1.0.229, serde_json 1.0.154, tracing 0.1.44, tracing-subscriber 0.3.23, uuid 1.29.3 (v7), thiserror 2.0.21, anyhow 1.0.105, clap 4.6.10, tower 0.5.3, tower-http 0.7.1, ulid 3.0.0, chrono 0.4.45, tokio-tungstenite 0.30.0.
- **Sandbox toolchain (ENVIRONMENT.json, 2026-12-04):** Linux x86_64 (kernel 5.10.134), 2 CPUs; Python 3.12.16, uv 0.13.12, Node v24.23.0, pnpm 9.15.9 (installed via npm), FFmpeg 7.1.5, git 2.47.3; Rust stable 1.100.1 installed via rustup at turn start. No Chromium/Chrome, no GPU, no local LLM server ports listening (lm_studio_1234 / unsloth_8000 / unsloth_8888 / ollama_11434 all closed) — CI tests must use deterministic local fixtures/mock servers.
- **`Chromium for Testing` version & SHA-256:** _TBD in M1-03_
