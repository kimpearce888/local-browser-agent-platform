# Product Requirements Document (PRD v5.0)

## Local Browser Agent Platform (LBAP)

**A 100% free, open-source, local-LLM-first replacement for Browser Use Cloud's Agent and Browser Infrastructure capabilities**

| Control | Value |
|---|---|
| Document | Product Requirements Document (PRD) |
| Version | 5.0 — Audit-Hardened, Cross-Platform, Local-LLM-First Production Spec |
| Companion | `Local_Browser_Agent_Platform_PSD_v5.md` |
| Target Platforms | Linux x86_64/ARM64, macOS Apple Silicon/Intel, Windows x86_64 |
| Core Engine | Pinned upstream Python `browser-use` (`>=1.0.11` locked via `uv.lock`) + `browser-harness` |
| Control Plane & UI | Rust 8-crate core daemon + Local Web Control Plane (`127.0.0.1`, optional desktop wrapper) + `lbap` CLI + Dual-Era MCP Server |
| Primary LLM Focus | Local inference servers first: LM Studio, Unsloth Studio, Ollama, llama.cpp, vLLM, SGLang; opt-in BYOK remote providers |

---

## 1. Product Vision & Mandate

Build the best open-source, zero-cost, self-owned replacement for **Browser Use Cloud (`https://cloud.browser-use.com/`)** covering both commercial product surfaces:

1. **Browser Use Agents:** durable runs, long-lived sessions, follow-up tasks (`add_new_task()`), message queues, workspaces, pre-run file staging, structured outputs, completion judging, human-in-the-loop checkpoints, rerunnable scripts, native `SKILL.md` support, event observability, model qualification, and Cloud V4-compatible REST API + CLI + MCP.
2. **Browser Infrastructure:** standalone managed Chromium sessions, authenticated CDP endpoints (Playwright/Puppeteer compatible), persistent versioned profiles, live interactive viewing & human takeover, MP4 video recordings, redacted HAR 1.2 network capture, Manifest V3 extensions, proxy profiles, network egress policies, challenge/CAPTCHA handling, downloads, and authenticated local/LAN sharing.

LBAP goes **beyond** Browser Use Cloud by delivering:
- **Zero vendor lock-in or billing:** no Browser Use Cloud account, no credits, no vendor telemetry, no paid concurrency tiers.
- **First-class Local-LLM engineering:** automatic context-window clamping, GPU/VRAM slot scheduling for multi-agent teams, LM Studio/Unsloth Studio/Ollama native auto-configuration, text-only DOM mode for non-VLM models, local search replacing billed `web_search=True`, and an independent post-run completion judge pipeline.
- **Cross-platform local reach:** runs natively on Linux, macOS Apple Silicon, and Windows via a Rust daemon + local Web Control Plane (which also natively powers authenticated LAN share links and headless server administration).
- **Real defense-in-depth security:** a decoupled **Split Sandbox** (Chromium isolated from the Python REPL so model-authored Python can never read browser cookies/profiles) plus a **Split-Plane Egress Proxy** that safely bridges local LLM inference while blocking SSRF, private-network pivoting, and hidden telemetry.

## 2. Phased Shippable Milestones (Replacing v4's Unbuildable Monolith)

Instead of an unshippable one-shot 64-crate monolith, LBAP ships in **4 complete, end-to-end verified milestones** over a lean **8-crate Rust workspace**:

- **Milestone 0 (Bootstrap & Research Lock):** Host capability probe, pinned `browser-use >= 1.0.11` + `uv.lock`, vendored Cloud V4 OpenAPI 3.1 JSON + SHA-256 provenance, and compiling 8-crate workspace skeleton.
- **Milestone 1 (Core Local Agent + Browser Infra + Local LLM Excellence):** Rust-owned Chromium supervisor, authenticated CDP gateway & single CDP Multiplexer, Python `host-worker` (`Browser(cdp_url=...)`), LM Studio/Unsloth/Ollama adapters, context clamping, GPU/VRAM slot scheduler, non-VLM mode, local search, independent judge, persistent profiles, interactive live viewer + human takeover, and local Web Control Plane.
- **Milestone 2 (Cloud V4 Parity, Observability, CLI & MCP):** Full `/api/v4` facade verified against vendored OpenAPI JSON and real `browser-use-sdk`, durable workspaces/queues, wall-clock-paced MP4 video recording, redacted HAR 1.2 network capture, Manifest V3 extensions, proxy & stealth backend plugins, challenge detection, LAN session sharing, `SKILL.md`/`agent_helpers.py`, `lbap` CLI, and dual-era MCP server (`rmcp`).
- **Milestone 3 (Split-Sandbox Security, Vaults, Workflows & Multi-Agent Teams):** Decoupled Split Sandbox, Split-Plane Egress Proxy (covering both Chromium and Python), encrypted secrets vault + origin-verified credential fill broker + TOTP + 1Password adapter, action-digest Approval Engine, verified SQLite ZDR (`secure_delete` + `wal_checkpoint` + `VACUUM`), versioned deterministic workflows/scripts with AI repair, cron/webhook scheduler, OAuth2+PKCE connectors, webhooks, and GPU-aware multi-agent DAG teams.
- **Milestone 4 (Self-Hosted Server, Cluster, Enterprise & Packaging):** PostgreSQL + S3/MinIO adapters, mTLS gRPC worker nodes with fencing-token leases, multi-user RBAC + OIDC SSO + append-only audit + backup/restore, payment/tokenization adapters (Stripe Link, Agentcard scoped CDP observer, Evervault CA proxy), Linux `.deb`, Docker Compose, cross-platform builds, SBOM, and full release evidence.

## 3. Core Functional Requirements

### 3.1 Upstream Engine & Local-LLM Excellence
- **FR-01:** Bundle/manage an isolated Python 3.12 runtime pinned strictly to verified stable `browser-use >= 1.0.11` and its exact `uv.lock` (`browser-harness`, `pydantic-ai`, `pillow`, `mcp`). Preserve the full persistent Python REPL, Browser Harness helpers, raw CDP, and custom `Tools`. Never rewrite the agent loop in Rust or call removed 0.x APIs.
- **FR-02:** Enforce one active `Agent` per `Browser` session; support sequential follow-ups via `Agent.add_new_task()`. Record worker crashes as `interrupted` without falsely claiming in-memory REPL restoration.
- **FR-03:** Provide first-class local provider templates & auto-discovery for **LM Studio** (using `/api/v1/models/*` for lifecycle and `/v1/chat/completions` or `/v1/responses` for tool-calling inference), **Unsloth Studio** (`Authorization: Bearer sk-unsloth-...`), **Ollama** (`/api/show` + `/v1/chat/completions`), `llama.cpp`, `vLLM`, `SGLang`, and arbitrary OpenAI-compatible/Pydantic AI endpoints. Opt-in BYOK remote providers require explicit user selection and show a visible external-network badge.
- **FR-04:** Dynamically query loaded model context limits and clamp `browser-use`'s `max_context_chars` automatically (avoiding OOM/crawling on 8k–32k local models).
- **FR-05:** Provide a **GPU/VRAM Slot Scheduler** so concurrent agents/teams batch by `(provider_id, model_id)` and respect local parallel slot limits instead of thrashing GGUF weights in/out of VRAM.
- **FR-06:** Provide a **Local-Model Assist Mode** (concise `browser-harness` prompt idioms + consecutive-traceback circuit breaker), **Text-Only DOM Mode** for non-VLM models, a **Local Web Search Tool** (SearXNG/DuckDuckGo) replacing billed `web_search=True`, and an **Independent Post-Run Completion Judge** when the user selects a separate judge model.
- **FR-07:** Run a deterministic per-model **Capability Qualification Suite** measuring reachability, chat, tool calling, Python REPL execution, vision/screenshot reasoning, structured JSON output, streaming cancellation, context window, and tokens/sec.

### 3.2 Browser Infrastructure, Live Viewer & Profiles
- **FR-08:** Rust spawns, supervises, and terminates all Chromium process trees (`Chromium for Testing` verified by SHA-256 or user-selected Chromium/Chrome) and ALWAYS passes an authenticated local `Browser(cdp_url=...)` to Python. Support `allowResizing` and `pdfRendererEnabled` creation flags.
- **FR-09:** One Rust **CDP Frame & Event Multiplexer** owns `Page.startScreencast` and target subscriptions per browser session, fanning out to the WebSocket Live Viewer, Wall-Clock-Paced MP4 Recorder, HAR 1.2 Collector, and scoped secondary observers.
- **FR-10:** Live Viewer enforces exclusive input leases (`agent` | `human` | `readonly`), locks viewport dimensions while an agent is active, handles clipboard (`Ctrl+C`/`Ctrl+V`) and IME composition via CDP `Input.insertText`, and provides a one-click **"Open Native Chromium Window"** fallback for `<select>` popups, JS dialogs, audio, and DevTools.
- **FR-11:** Human-in-the-loop handoff supports both timeout-safe awaited intervention (external Rust timer paused during `awaiting_human`) and clean run-ending checkpoints with same-session continuation.
- **FR-12:** Persistent browser profiles enforce exclusive write leases, clone-on-use, CAS revision commits, encrypted export/import, and **automatic Chromium cache stripping** (`Cache/`, `Code Cache/`, `GPUCache/`, `Service Worker/CacheStorage/`, `Crashpad/`) on snapshot/sync. Local Chrome import explicitly warns about OS keyring cookie encryption on Linux.
- **FR-13:** Support Manifest V3 extension ZIP upload, manifest & permission review, SHA-256 pinning, and per-profile enable/disable.

### 3.3 Cloud V4 Parity, Observability, Skills, CLI & MCP
- **FR-14:** Expose native `/api/v1` and a Cloud V4 compatibility facade `/api/v4` backed by the same domain services, verified route-by-route against vendored `docs/reference/browser-use-cloud-v4.openapi.json` and tested with the real Python `browser-use-sdk`. Accept local scoped keys via `X-Browser-Use-API-Key`, preserve `DELETE /sessions/{id}` soft-delete vs `POST /sessions/{id}/purge`, and absorb `POST /api/v4/feedback` locally.
- **FR-15:** Support durable Workspaces (pre-run uploads, safe normalized paths, provenance, quotas) and durable Session Message Queues delivered at safe turn boundaries.
- **FR-16:** Record opt-in session videos in **MP4** (default for V4 compatibility, wall-clock PTS paced) and capture redacted **HAR 1.2** network traces.
- **FR-17:** Support Browser Use native `SKILL.md` skills and workspace `agent_helpers.py` helpers, plus versioned deterministic Workflows/Scripts with AI-assisted candidate repair and Cron/Webhook scheduling.
- **FR-18:** Provide a full `lbap` CLI (JSON output, stable exit codes) and a Dual-Era MCP server via `rmcp` supporting `2026-07-28` stateless core (`server/discover`, `Mcp-Method`/`Mcp-Name`, MRTR) and `2025-11-25` legacy handshake compatibility over stdio and authenticated Streamable HTTP.

### 3.4 Security, Privacy & Honest External Boundaries
- **FR-19:** Enforce **Split Sandbox** (Chromium isolated from Python REPL; Python never sees Chromium profile directories, `$HOME`, or host keyrings) and **Split-Plane Egress Proxy** (bridges ONLY configured local LLM inference paths while blocking SSRF, DNS rebinding, private/metadata IPs, and PostHog/Browser Use telemetry & feedback endpoints across both Chromium and Python). Never silently downgrade Restricted mode to Trusted Host.
- **FR-20:** Provide an encrypted Secrets Vault (OS keyring + Argon2id/XChaCha20-Poly1305), Origin-Verified Credential Fill Broker (secrets never returned to Python), TOTP/2FA generator, action-digest Approval Engine, canary redaction, and verified ZDR mode (`PRAGMA secure_delete = ON`, `wal_checkpoint(TRUNCATE)`, `VACUUM`, plus local-LLM-log disclosure).
- **FR-21:** Implement clean, tested provider adapters—never false local bundling—for residential proxies, user-supplied/licensed stealth Chromium, external CAPTCHA solvers, 1Password, OAuth2+PKCE connected apps (user-owned OAuth credentials), and M4 payment tokenization (Stripe Link, Agentcard scoped CDP observer, Evervault TLS CA proxy).

## 4. Explicit Non-Goals (Intentional Scope Cuts from v4.0)
- No Rust rewrite of the Browser Use agent loop.
- No Playwright Firefox/WebKit parallel browser engines (Chromium/CDP focus ensures 100% Browser Use parity).
- No native Linux iMessage / macOS iMessage bridge.
- No SAML 2.0 / SCIM enterprise IAM bloat in core releases (OIDC + RBAC in M4 is sufficient).
- No `x402` crypto billing clone of Browser Use Cloud's SaaS pay-per-request monetization.
- No GTK4-only UI restriction (Web Control Plane unlocks macOS Apple Silicon, Windows, Linux, LAN sharing, and headless server admin cleanly).
- No bundled proprietary stealth binaries, residential IP networks, hosted CAPTCHA solvers, or hidden cloud fallbacks.
