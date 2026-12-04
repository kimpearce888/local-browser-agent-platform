# Product Specification Document (PSD v5.0)

## Local Browser Agent Platform (LBAP)

**Implementation-level architecture, module contracts, protocols, and verification gates**

| Control | Value |
|---|---|
| Document | Product Specification Document (PSD) |
| Version | 5.0 — Audit-Hardened Implementation Contract |
| Companion | `Local_Browser_Agent_Platform_PRD_v5.md` |
| Rust Workspace | 8 cohesive crates (`core-domain`, `storage`, `browser-runtime`, `agent-runtime`, `policy-security`, `api-server`, `mcp-cli`, plus `ui/` & `python/host-worker`) |
| Persistence | SQLite WAL (M1–M3 zero-config desktop/single-node); PostgreSQL + S3/MinIO adapter (M4 cluster) |
| Engine Pin | Verified stable `browser-use >= 1.0.11` locked in `python/uv.lock` |

---

## 1. System Architecture

```text
Web Control Plane (ui/, served on 127.0.0.1; optional desktop shell)
  │   HTTP/REST (/api/v1, /api/v4) + WebSocket (events, live screencast, input)
  ▼
Rust Daemon (api-server + mcp-cli + core-domain + storage)
  ├─ GPU / VRAM Slot Scheduler (model-affinity & slot queue for local LLMs)
  ├─ Session & Run Supervisor (durable SQLite WAL / Postgres + monotonic run_events)
  ├─ Browser Runtime (browser-runtime)
  │    ├─ Managed Chromium Process Tree (Rust-owned process group/cgroup, dedicated profile)
  │    ├─ Authenticated CDP Gateway (scoped tokens, exclusive control lease, Playwright tunnel)
  │    └─ Single CDP Frame & Event Multiplexer (owns Page.startScreencast)
  │         ├─ Live Viewer WebSocket Fan-Out (bounded acks, adaptive FPS)
  │         ├─ Wall-Clock-Paced MP4 Recorder (FFmpeg/GStreamer, PTS ticker)
  │         ├─ HAR 1.2 Network Collector (redacted headers/cookies/queries)
  │         └─ Scoped Secondary Observer (e.g., Agentcard checkout interceptor)
  ├─ Agent Runtime (agent-runtime)
  │    ├─ Unix Socket IPC Server (lbap.ipc.v1, inherited FD / protected socket auth)
  │    └─ Isolated Python Host Worker (python/host-worker, separate sandbox!)
  │         ├─ Pinned browser-use (>=1.0.11) + browser-harness + Pydantic AI
  │         ├─ Connects ONLY via Browser(cdp_url=...) & local search/handoff Tools
  │         └─ Upstream Persistent Python REPL Subprocess (zero access to Chromium profile!)
  └─ Policy & Security Plane (policy-security)
       ├─ Split Sandbox Controller (separate isolation for Chromium vs Python REPL)
       ├─ Split-Plane Egress Proxy (bridges ONLY configured LLM inference routes to
       │    LM Studio/Unsloth/Ollama; blocks SSRF, RFC1918, metadata & telemetry/feedback)
       ├─ Secrets Vault (OS keyring + Argon2id/XChaCha20-Poly1305) & Origin-Verified Fill Broker
       └─ Approval Engine (action-digest bound, double-submit prevention)
```

## 2. Lean 8-Crate Monorepo Layout

```text
local-browser-agent-platform/
├── Cargo.toml / Cargo.lock / rust-toolchain.toml
├── AGENTS.md / CLAUDE.md / README.md / START_PROMPT_CHAT_Z_AI.md
├── .agent/
│   ├── memory/                  # MEMORY, ARCHITECTURE_INVARIANTS, DECISION_LOG, RESEARCH_NOTES, PITFALLS_AND_FIXES, ENVIRONMENT
│   └── state/                   # TODO, PROGRESS, COMPLETED, PENDING, HANDOVER, TRACEABILITY
├── .claude/skills/              # 9 domain & workflow playbooks
├── .github/workflows/ci.yml     # Automated GitHub Actions verification
├── crates/
│   ├── core-domain/             # Entities, ULID/UUIDv7 IDs, state machines, traits, event envelope, errors, GPU slot scheduler, teams/DAG
│   ├── storage/                 # SQLite WAL (+ M4 Postgres), migrations, atomic workspace/artifact/profile FS store, ZDR secure purge
│   ├── browser-runtime/         # Chromium download/supervisor, profile leases & cache-stripped snapshots, extensions, CDP gateway & multiplexer, MP4 recorder, HAR capture
│   ├── agent-runtime/           # Rust<->Python Unix IPC, local LLM adapters (LM Studio/Unsloth/Ollama/etc.), context clamping, qualification suite, post-run judge, SKILL.md loader, workflows/scripts
│   ├── policy-security/         # Split sandbox, Split-Plane Egress Proxy, network/proxy policies, stealth plugin, vault, fill broker, TOTP, 1Password, approvals, M4 payment adapters
│   ├── api-server/              # Axum REST (/api/v1 + Cloud V4 /api/v4), WebSocket/SSE streams, webhooks, OAuth2+PKCE, sharing, OpenAPI, M4 RBAC/OIDC/cluster coordinator
│   └── mcp-cli/                 # `lbap` CLI (clap) + Dual-Era MCP server (`rmcp`: 2026-07-28 stateless & 2025-11-25 legacy)
├── python/
│   ├── pyproject.toml / uv.lock # Exact pinned browser-use >=1.0.11 & transitive hashes
│   └── host_worker/             # Thin worker entrypoint, telemetry kill-switch, local search tool, handoff tool, SKILL.md bridge, IPC client
├── ui/                          # Local Web Control Plane (TypeScript/React/Vite served by api-server + optional Tauri desktop wrapper)
├── docs/
│   ├── specs/                   # PRD v5.0 & PSD v5.0
│   ├── reference/               # Vendored browser-use-cloud-v4.openapi.json + provenance SHA-256
│   ├── adr/                     # Architecture Decision Records
│   └── release/                 # Milestone & release verification evidence
├── packaging/                   # Linux .deb, optional lbap-netd helper, Docker Compose, cross-platform scripts
└── scripts/                     # bootstrap_workspace.py, agent_status.py, git_sync.py
```

## 3. Binding Subsystem Specifications

### 3.1 Python Host Worker & IPC (`crates/agent-runtime` + `python/host_worker`)
- **Startup sequence:**
  1. Set `ANONYMIZED_TELEMETRY=false` and disable Browser Harness telemetry BEFORE importing `browser_use`. Unset `BROWSER_USE_API_KEY` unless explicitly configured by user.
  2. Assert exact installed `browser_use.__version__` and `browser_harness.__version__` against `python/uv.lock`.
  3. Connect to Rust supervisor over session Unix socket (`lbap.ipc.v1`, length-prefixed JSON, authenticated via one-time token passed over inherited FD or `0600` secret file — never argv).
- **Execution rules:**
  - Construct `Browser(cdp_url=session_cdp_url, keep_alive=keep_alive)`.
  - Clamp `max_context_chars` from the resolved model's context length (`int(ctx_tokens * 3.0 * 0.72)`).
  - Keep `web_search=False` and register LBAP's local search tool in `Tools`.
  - When `independent_judge_model` is configured, pass `judge=False` to `Agent` and let Rust/worker run a separate post-run judge call after `Agent.run()` returns.
  - Manage active execution timeout in Rust (suspending the timer while `run.state == awaiting_human`) so human 2FA/checkout handoffs are never killed mid-wait by `Agent.run(timeout=...)`.
  - Never expose SQLite paths, raw vault secrets, or Chromium profile directories to the Python worker.

### 3.2 Local LLM Provider Matrix (`crates/agent-runtime`)
- **LM Studio (0.4+):** Probe `GET /api/v1/models` for loaded models and context lengths, support `/api/v1/models/load` & `/unload`, send tool-calling inference strictly to `/v1/chat/completions` or `/v1/responses` (never `/api/v1/chat`).
- **Unsloth Studio:** Support configurable host/port (`127.0.0.1:8000`/`8888`) with mandatory `Authorization: Bearer sk-unsloth-...` stored in the Secrets Vault; support OpenAI and Anthropic request dialects.
- **Ollama:** Probe `GET /api/tags` + `POST /api/show` for `num_ctx` and vision capability; run inference via `/v1/chat/completions`.
- **llama.cpp / vLLM / SGLang / Generic OpenAI-compatible / Pydantic AI:** Full config + qualification support.
- **GPU/VRAM Slot Scheduler:** Admission semaphore per `(provider_id, model_id)` with configurable `max_concurrent_turns` and loaded-model affinity to prevent VRAM thrashing on single-GPU setups.
- **Capability Qualification Suite:** Automated local-fixture benchmark storing structured capability results (`reachable`, `chat`, `tool_calling`, `python_repl_exec`, `vision_screenshot`, `structured_json`, `streaming_cancel`, `context_window_tokens`, `tokens_per_sec`).

### 3.3 Chromium Supervisor, CDP Multiplexer & Recorder (`crates/browser-runtime`)
- Rust manages pinned `Chromium for Testing` downloads (verified SHA-256) or user-selected Chrome/Chromium executables.
- Process trees are owned via process groups/cgroups (Linux) or Job Objects (Windows). `stop` kills all descendants and verifies exit before releasing the profile lease.
- **Single CDP Multiplexer:** Owns `Page.startScreencast` (bounded in-flight acks) and fans frames out to:
  1. WebSocket Live Viewer (adaptive JPEG/WebP quality & FPS, read-only/human lease checks, viewport locked during agent runs, clipboard/IME bridged via `Input.insertText`, one-click native Chromium window fallback).
  2. Wall-Clock-Paced MP4 Recorder (ticks at configured FPS, e.g. 15 FPS, duplicating last frame on static pages into FFmpeg/GStreamer H.264 MP4; WebM fallback if H.264 unavailable).
  3. HAR 1.2 Network Collector (redacts `Authorization`, `Cookie`, `Set-Cookie`, `Proxy-Authorization`, and secret canary values before persistence).
  4. Optional scoped secondary observer lease (e.g., M4 Agentcard checkout interception).
- **Profile Snapshots:** Strip `Cache/`, `Code Cache/`, `GPUCache/`, `GrShaderCache/`, `ShaderCache/`, `GraphiteDawnCache/`, `Service Worker/CacheStorage/`, and `Crashpad/` before compressing/encrypting.

### 3.4 Split Sandbox & Split-Plane Egress Proxy (`crates/policy-security`)
- **Split Sandbox:** Chromium runs with its own native sandbox enabled (no `--no-sandbox` in Restricted mode). The Python REPL worker runs in an independent sandbox with read-only Python runtime + writable session workspace + private `/tmp` + IPC socket, and **zero access** to Chromium `user_data_dir`, `$HOME`, `~/.ssh`, or host keyring sockets. On Ubuntu 24.04 with `apparmor_restrict_unprivileged_userns=1`, detect honestly and use rootless container / `lbap-netd` helper when available — never silently downgrade to Trusted Host.
- **Split-Plane Egress Proxy:** Host-side authenticated proxy enforcing per-session domain/CIDR policies across BOTH Chromium and Python:
  - Bridges ONLY explicitly configured LLM inference routes to local LM Studio/Unsloth/Ollama (blocking admin routes like LM Studio model download/unload from untrusted Python).
  - Resolves DNS right before `connect()` and blocks loopback, RFC1918, CGNAT, link-local, multicast, unspecified, IPv4-mapped IPv6, and cloud metadata IPs unless explicitly whitelisted by admin.
  - Blocks PostHog and Browser Use telemetry/feedback hosts by default.
- **ZDR Hygiene:** Avoid inserting sensitive ZDR payloads into SQLite where possible; run `PRAGMA secure_delete = ON;`, `PRAGMA wal_checkpoint(TRUNCATE);`, `VACUUM;`, remove session temp directories, and surface an explicit UI disclosure about local LLM server disk logging.

### 3.5 API (`/api/v1` & `/api/v4`), CLI & Dual-Era MCP (`crates/api-server`, `crates/mcp-cli`)
- Vendor `https://docs.browser-use.com/cloud/openapi/v4.json` once in M0 to `docs/reference/browser-use-cloud-v4.openapi.json` with SHA-256 in `docs/reference/browser-use-cloud-v4.provenance.md`.
- Build automated OpenAPI route-coverage tests AND real `browser-use-sdk` integration tests pointed at `http://127.0.0.1:<port>/api/v4`.
- Implement `lbap` CLI (JSON mode + stable exit codes) and Dual-Era MCP server via `rmcp` (`2026-07-28` stateless `server/discover` + routing headers + MRTR + `2025-11-25` legacy handshake & SSE compatibility).

## 4. State Machines & Data Integrity
- **Run states:** `created -> validating -> queued -> provisioning -> running <-> awaiting_human -> completed | failed | timed_out | cancelled | interrupted -> recovery_required`.
- **Separate Result Fields:** Never collapse execution status and task success; persist `run_status`, `is_done`, `is_successful` (nullable), `judgement`, `final_result`, `structured_output`, and `usage` independently.
- **Idempotency & Event Ordering:** Unique `(project_id, idempotency_key)` on side-effecting creates; unique monotonic `(run_id, sequence)` on `run_events` committed transactionally with state changes.

## 5. Mandatory Verification Gates (Per Milestone)
Every milestone M0–M4 requires:
1. `cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
2. `cd python && uv run --frozen ruff check . && uv run --frozen pytest -v`
3. `cd ui && pnpm typecheck && pnpm lint && pnpm test && pnpm build`
4. `python3 scripts/agent_status.py --strict` (0 forbidden stubs)
5. Real end-to-end milestone test evidence saved in `docs/release/M<N>_EVIDENCE.md` and pushed to GitHub.
