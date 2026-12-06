# Master Task Backlog — LBAP v5.0

Legend: `[ ]` Not started | `[~]` In progress | `[x]` Verified complete (must exist in `COMPLETED.md` & pushed to GitHub) | `[!]` Blocked (must exist in `PENDING.md`)

---

## Milestone 0: Bootstrap, Research Verification & Skeleton

- [x] **M0-01** Verify GitHub remote (`origin main`), configure `core.filemode false`, confirm `docs/specs/Local_Browser_Agent_Platform_PRD_v5.md` and `PSD_v5.md` are present, and verify alignment with `.agent/memory/ARCHITECTURE_INVARIANTS.md`.
- [x] **M0-02** Run `python3 scripts/bootstrap_workspace.py` to capture host OS, CPU/RAM/GPU, Rust, Python 3.12, `uv`, Node/pnpm, Chromium, FFmpeg, and sandbox/container capabilities into `.agent/memory/ENVIRONMENT.json`.
- [x] **M0-03** Research & pin exact latest stable `browser-use` (`>=1.0.11`), `browser-harness`, `pydantic-ai`, `pillow`, and `mcp` into `python/pyproject.toml` and `python/uv.lock`; log verification in `.agent/memory/RESEARCH_NOTES.md` and ADR-009.
- [x] **M0-04** Fetch and commit immutable Browser Use Public API V4 OpenAPI 3.1 JSON to `docs/reference/browser-use-cloud-v4.openapi.json` with UTC timestamp + SHA-256 in `docs/reference/browser-use-cloud-v4.provenance.md`.
- [x] **M0-05** Scaffold the 8-crate Rust workspace (`crates/core-domain`, `crates/storage`, `crates/browser-runtime`, `crates/agent-runtime`, `crates/policy-security`, `crates/api-server`, `crates/mcp-cli`), `ui/` web control plane, `python/host_worker/`, and `rust-toolchain.toml`.
- [x] **M0-06** **Milestone 0 Gate:** Clean workspace builds (`cargo check --workspace`, `uv sync --frozen`, UI typecheck/build), `python3 scripts/agent_status.py --strict`, save `docs/release/M0_EVIDENCE.md`, push to GitHub, and tag `m0-verified`.

---

## Milestone 1: Core Local Agent + Browser Infra + Local LLM Excellence

- [x] **M1-01** Implement `core-domain` entities, ULID/UUIDv7 IDs, state machines (Run, Session, Browser, ProfileLease, HumanLease), error taxonomy, and durable event envelope.
- [x] **M1-02** Implement `storage` SQLite WAL engine, migrations, transactional event log (`run_events`), idempotency keys, and atomic filesystem artifact/workspace store (`XDG` paths, traversal/symlink protection).
- [x] **M1-03** Implement `browser-runtime` Chromium manager: pinned Chromium for Testing detection/download with SHA-256 verification, Rust-owned process groups/cgroups, dedicated `user_data_dir`, profile exclusive write leases, and clean process-tree teardown.
- [x] **M1-04** Implement `browser-runtime` authenticated CDP Gateway (loopback default, scoped capability tokens, token redaction) and single **CDP Frame & Event Multiplexer** (`Page.startScreencast` with bounded backpressure & ack).
- [x] **M1-05** Implement `agent-runtime` Rust<->Python Unix-socket IPC (`lbap.ipc.v1`, inherited FD / protected socket auth) and Python `host_worker` wrapping pinned `browser-use` via `Browser(cdp_url=...)`, disabling telemetry before import, enforcing one-Agent-one-Browser and sequential `add_new_task()`.
- [x] **M1-06** Implement Local-LLM Provider Engine: auto-discovery & adapters for **LM Studio** (split `/api/v1/models/*` lifecycle vs `/v1/chat/completions`), **Unsloth Studio** (`Authorization: Bearer sk-unsloth-...`), **Ollama** (`/api/show`), llama.cpp, vLLM, SGLang, and generic OpenAI-compatible/Pydantic AI endpoints.
- [x] **M1-07** Implement Local-LLM Reliability Layer: dynamic `max_context_chars` auto-clamping from server metadata, **GPU/VRAM Slot Scheduler**, non-VLM text-only DOM mode, local search tool (SearXNG/DuckDuckGo) replacing Cloud `web_search=True`, independent post-run completion judge pipeline, and real per-model Capability Qualification Suite.
- [x] **M1-08** Implement Persistent Profiles (create, clone-on-use, versioned snapshots stripping Chromium caches, conflict-safe CAS commit, encrypted export/import, explicit local Chrome copy warning).
- [x] **M1-09** Implement Human-in-the-Loop Handoff & Live Viewer: WebSocket screencast streaming to Web UI, CSS-coordinate mouse/keyboard/wheel/clipboard/IME handling, viewport lock during agent runs, exclusive control lease, timeout-safe in-run awaited handoff / checkpoint fallback, and "Open Native Chromium Window" fallback.
- [x] **M1-10** Implement Local Web Control Plane (`ui/` served on `127.0.0.1`): Setup Wizard, Overview, Agents, Runs & Live Viewer, Sessions, Browsers, Profiles, Models & Qualification, and Diagnostics.
- [x] **M1-11** (verified `docs/release/M1_EVIDENCE.md`; tag `m1-verified`) **Milestone 1 Acceptance Gate:** End-to-end automated test (local fixture LLM + local Chromium) proving setup -> qualify -> run -> live viewer -> human takeover -> return -> follow-up (`add_new_task()`) -> persistent profile survives restart -> zero orphan processes -> zero outbound telemetry -> save `docs/release/M1_EVIDENCE.md`, push to GitHub, tag `m1-verified`.

---

## Milestone 2: Browser Use Cloud V4 Parity, Observability, CLI & MCP

- [x] **M2-01** (ADR-022; sessions/workspaces/session_messages tables + Session/Workspace/Queue stores, 21 new tests) Implement durable Sessions, Workspaces (pre-run staging, uploads, downloads, provenance, quotas), and Session Message Queues (append, reorder, cancel-before-claim, safe turn boundary delivery).
- [x] **M2-02** (ADR-023; /api/v4 facade on shared stores, 58-op surface equality vs vendored openapi + schema-validated round-trips; 501 pointers for share M2-07 / proxy M2-06) Implement Cloud V4 Compatibility API (`/api/v4`) backed by the same domain services as `/api/v1`, generated/verified route-by-route against `docs/reference/browser-use-cloud-v4.openapi.json` (Runs, Sessions, Budgets/Compact, Queues, Share, Workspaces, Browsers incl. `allowResizing` & `pdfRendererEnabled`, Profiles, Extensions, Network Policies, Integrations, Wallet Status, local `/feedback` sink).
- [x] **M2-03** (ADR-024; live harness scripts/sdk_compat_harness.py: real browser-use-sdk 3.12.1 vs /api/v4 -> 42 PASS / 4 EXPECTED-FAIL / 0 FAIL; report docs/compat/browser-use-sdk-3.12.1-vs-lbap-v4.md; 8 facade fixes: presign flow+PUT transport, RunSummary cancel, string metadata map, categories-as-strings, RunEvent wire form + API-caused events, FK-safe session cascade, share-null, attachment resolution) Run real `browser-use-sdk` (Python) integration test suite directly against `http://127.0.0.1:<port>/api/v4` and record exact compatibility report.
- [x] **M2-04** (ADR-025; canonical usage JSON {inputTokens,outputTokens,steps,hasErrors,costUsd?} from browser-use 1.0.9 result.usage+cost_usd via defensive _history_usage; facade never invents prices — cost only from worker-reported costUsd, unknown price stays honest 0.0000; usd() 4dp strings; SDK gate 43 PASS/4 declared/0 FAIL with usage assertion; Rust test usage_reporting_makes_cost_totals_real) Implement Wall-Clock-Paced MP4 Video Recording (via CDP Multiplexer + FFmpeg/GStreamer, opt-in default, `disabled|capturing|finalizing|available|failed|purged`) and CDP Network Capture + HAR 1.2 export with secret/header redaction.
- [x] **M2-05** (ADR-026; facade owns BrowserRuntimeState{ChromiumSupervisor, resolved executable, live registry}; browsers.create launches REAL chromium under a profile lease and returns the real browser-wide DevTools WS URL from DevToolsActivePort; no executable -> honest cdpUrl null + HTTP 502 on failed launch; stop = idempotent whole-process-group reap + lease release + durable exit status; boot reconciliation marks orphaned launched sessions terminal; metadata is a FLAT STRING MAP per SDK contract (nested objects break validation); liveUrl honestly null until viewer attach (M2-06); SDK gate 43 PASS/0 FAIL; real-spawn Rust test with playwright chromium) Implement Manifest V3 Browser Extension manager (ZIP validation, permission review UI, per-profile enable/disable, SHA-256 pin, audit).
- [ ] **M2-06** Implement Proxy Providers (direct, HTTP/S, SOCKS5, residential/sticky provider adapter, health check, byte accounting, authenticated local proxy endpoint) and Stealth Backend plugin interface (standard Chromium fingerprint profile + optional user-supplied/licensed stealth binary).
- [ ] **M2-07** Implement Challenge/CAPTCHA Detection (distinguishing CAPTCHA widget vs bot wall, routing to human handoff or optional external solver adapter) and authenticated local/LAN Session Sharing (expiring revocable capability URLs via Web Control Plane).
- [ ] **M2-08** Implement full `lbap` CLI (JSON output, stable exit codes, all resource command groups) and `mcp-cli` Dual-Era MCP Server via `rmcp` (`2026-07-28` stateless `server/discover` + routing headers + MRTR, plus `2025-11-25` legacy compatibility, stdio & Streamable HTTP).
- [ ] **M2-09** Implement `SKILL.md` and `agent_helpers.py` native compatibility so Browser Use skills work seamlessly locally.
- [ ] **M2-10** **Milestone 2 Acceptance Gate:** OpenAPI contract parity tests, `browser-use-sdk` E2E tests, external Playwright-over-CDP test, MP4 playback + HAR validation, CLI & MCP integration tests -> save `docs/release/M2_EVIDENCE.md`, push to GitHub, tag `m2-verified`.

---

## Milestone 3: Split-Sandbox Security, Vaults, Workflows & Multi-Agent Teams

- [ ] **M3-01** Implement **Split Sandbox** (`policy-security`): separate Chromium isolation (native sandbox intact / container or OS sandbox) from Python REPL sandbox (zero access to Chromium profile dir, `$HOME`, SSH/keyring sockets); handle Ubuntu 24.04 AppArmor userns detection honestly without silent downgrade to Trusted Host.
- [ ] **M3-02** Implement **Split-Plane Egress Gateway**: per-session network policy enforcement across BOTH Chromium and Python REPL (`requests`/`httpx`/raw sockets), DNS rebinding & redirect/IPv6/RFC1918/link-local/metadata blocking, PostHog/Browser Use feedback blocking, and narrow inference-only bridge to configured local LLM endpoints.
- [ ] **M3-03** Implement Secrets Vault (OS keyring + Argon2id/XChaCha20-Poly1305 fallback), domain-bound native credential fill broker (origin-verified focused frame, secrets never returned to Python), TOTP/2FA generator, 1Password CLI/Connect adapter, and canary redaction across DB/logs/events/HAR/support bundles.
- [ ] **M3-04** Implement Approval Engine (policy thresholds, action-digest binding so mutated amount/merchant/URL invalidates prior approval, double-submit prevention) and Zero Data Retention (ZDR) mode with SQLite `PRAGMA secure_delete = ON`, WAL checkpoint/truncation, `VACUUM`, temp cleanup, and local-LLM-log disclosure.
- [ ] **M3-05** Implement Reusable Versioned Workflows & Deterministic Scripts (save from run, code editor with diffs, no-LLM deterministic execution, AI-assisted candidate repair with test gate) and Cron/Interval/Webhook Scheduler with overlap policies.
- [ ] **M3-06** Implement Multi-Agent Team Orchestration (DAG dependencies, independent named agents with unique Browsers, shared workspace artifact handoff, integrated with GPU/VRAM Slot Scheduler).
- [ ] **M3-07** Implement Connected Apps OAuth2+PKCE framework (Gmail, Slack, GitHub, generic REST/MCP connectors; user-owned OAuth credentials), signed Inbound/Outbound Webhooks with retry/DLQ, and generic Messaging Bridges.
- [ ] **M3-08** **Milestone 3 Acceptance Gate:** Full security test suite (canary leak tests, host-file escape tests, SSRF/DNS-rebinding/Python-socket bypass tests, ZDR DB+FS forensic verification, concurrent 4-agent isolation & VRAM scheduling tests) -> save `docs/release/M3_EVIDENCE.md`, push to GitHub, tag `m3-verified`.

---

## Milestone 4: Self-Hosted Server, Cluster, Enterprise Controls & Packaging

- [ ] **M4-01** Implement PostgreSQL storage adapter + S3/MinIO-compatible artifact store while keeping SQLite single-node zero-dependency desktop mode clean.
- [ ] **M4-02** Implement Self-Hosted Cluster Coordinator & Remote Linux Workers (mTLS gRPC transport, enrollment tokens, heartbeat/capability reporting, PostgreSQL fencing-token leases, worker drain, safe crash recovery without duplicate side effects).
- [ ] **M4-03** Implement Multi-User Auth, Teams, RBAC, Scoped API Tokens, OIDC+PKCE SSO, Audit Trail (append-only export), Usage/Budget Ledger, and Backup/Restore CLI & verification.
- [ ] **M4-04** Implement Payment & Tokenized-Secret Provider Adapters (Stripe Link wallet status & approval flow, Agentcard concurrent CDP checkout interceptor with scoped secondary observer lease, Evervault TLS proxy + NSS `cert9.db` CA injection; zero raw PAN/CVV storage).
- [ ] **M4-05** Implement Cross-Platform Packaging & Release Artifacts: Linux `.deb` (+ optional `lbap-netd` helper), Docker Compose self-hosted stack, macOS/Windows build/packaging scripts, SBOM (CycloneDX/SPDX), `THIRD_PARTY_NOTICES.md`, user/admin/security/API/MCP docs.
- [ ] **M4-06** **Milestone 4 Final Release Gate:** Full workspace tests, clean-environment install/uninstall/backup/restore tests, benchmark report on measured hardware, `scripts/agent_status.py --strict` green, complete `docs/release/RELEASE_EVIDENCE.md`, push to GitHub, tag `v1.0.0`.
