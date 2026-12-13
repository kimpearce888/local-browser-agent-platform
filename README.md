<div align="center">

# LBAP — Local Browser Agent Platform

### The open, local-first browser-agent platform that runs the **whole stack on your machine** — server, agent worker, Studio UI, desktop app, CLI and MCP — using **your own model keys**, with a **loopback-only** security model.

**Self-hosted AI browser automation · Private computer-use agents · Open-source agent studio**

[![CI](https://github.com/kimpearce888/local-browser-agent-platform/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/kimpearce888/local-browser-agent-platform/actions/workflows/ci.yml)
[![Release](https://img.shields.io/badge/release-v2.0.2-blue)](https://github.com/kimpearce888/local-browser-agent-platform/releases/tag/v2.0.2)
[![License](https://img.shields.io/badge/license-Apache--2.0-green)](#-license)
[![Platform](https://img.shields.io/badge/platform-macOS%20%7C%20Windows%20%7C%20Linux-lightgrey)](#-quick-start-in-60-seconds)
[![MCP](https://img.shields.io/badge/MCP-23%20tools-purple)](#-one-platform-every-interface)
[![No telemetry](https://img.shields.io/badge/telemetry-none-brightgreen)](#-security--privacy-model)

🌐 **[Live landing page](https://kimpearce888.github.io/local-browser-agent-platform/)** · [Download v2.0.2](https://github.com/kimpearce888/local-browser-agent-platform/releases/tag/v2.0.2) · [Quick Start](#-quick-start-in-60-seconds) · [Feature Tour](#-what-you-get) · [How It Works](#️-architecture) · [Security](#-security--privacy-model) · [FAQ](#-faq) · [Roadmap](docs/ROADMAP.md) · [Code Audit](docs/AUDIT.md)

</div>

---

## 🎯 TL;DR — what is LBAP?

**LBAP (Local Browser Agent Platform) is an open-source, self-hosted platform for AI browser agents.** Give it a task in plain English and it drives a real Chromium browser — clicking, typing, filling forms, extracting data — while you watch a live screencast and can **take over at any moment**. Everything runs on your computer: the control-plane server, the per-run agent worker, SQLite storage, the secret vault, the scheduler. No cloud account, no per-hour browser billing, no data leaving your machine.

- **🧰 Frameworks** (Browser Use, Stagehand, Skyvern) give you a *library* — you build the server, UI, storage and packaging yourself.
- **☁️ Cloud platforms** (Browserbase, Browser Use Cloud, Steel) run your agents on *someone else's computer*, metered at $0.06 per browser-hour ($0/mo base; proxy $5/GB).
- **🔒 LBAP gives you the entire platform on *your* computer** — one installer, zero subscriptions, full source code.

> **Your agents. Your browser. Your machine.**

---

## ✨ What you get

### 🤖 A real agent, not a script

| Capability | What it means |
|---|---|
| **Autonomous browser control** | A real Chromium instance driven over the Chrome DevTools Protocol with a CDP multiplexer — navigation, clicks, typing, form fills, downloads, multi-tab work. |
| **Live viewer** | Watch every frame in the Studio — a real screencast over loopback WebSocket, not screenshots-after-the-fact. |
| **Human takeover** | Interrupt the agent at any moment: click, type, solve a challenge yourself — then hand control back. Verified server-side, not just promised. |
| **HAR + video recordings** | Sessions produce a real H.264 MP4 and a HAR 1.2 network log — with automatic secret-canary redaction. |
| **Full timeline** | Every step, tool call, token count and event is durably recorded and inspectable in the Studio. |

### 🖥️ A complete Studio, not just an API

A light-mode React Studio ships in the box: a task composer, the agent session view (timeline, files, takeover, live canvas), a Browsers view, run history, usage/cost tracking and full configuration — providers, secrets, stealth profile, integrations, webhooks, approvals.

### 🔌 One platform, every interface

| Interface | Details |
|---|---|
| **HTTP API** | 115+ endpoints across `/api/v1` (loopback-trusted) and `/api/v4` (key-gated) — runs, sessions, browsers, workspaces, files, recordings, workflows, teams, schedules, webhooks, approvals, integrations and more. |
| **CLI** | `lbap` — ~17 command groups (runs, sessions, cost caps, workspaces, skills, policies…) with loopback key auto-resolution: install, run, automate. |
| **MCP server** | 24 tools (`lbap_create_run`, `lbap_browser_action`, `lbap_session_fill_credential`, `lbap_share_create`, `lbap_resume`…) — wire any MCP client into your agent platform. |
| **Desktop app** | Native Tauri shell for macOS (dmg), Windows (NSIS) and Linux (AppImage + deb): one tray icon, the control plane on localhost. |

### 🧩 Agentic primitives that actually work

- **Workflows** — multi-step definitions with execution, versioning and a deterministic repair gate.
- **Agent teams** — task decomposition, handoffs, slot planning, per-task lifecycle.
- **Schedules** — cron, interval and webhook specs with skip-overlap protection, firing in-process every 30 s — no sidecar or external cron needed.
- **Webhooks & executions** — inbound `hooks/{token}` triggers, delivery records, resume.
- **Approvals** — human-in-the-loop grant/deny gates on sensitive steps.
- **Workspaces & files** — real staged directories, per-file byte-exact download, one-click `archive.zip`.
- **Secrets vault** — encrypted local credential store with a domain-bound fill endpoint and boot-time canary redaction.
- **Share links** — publish a session as a capability URL; the token *is* the credential.

---

## 🚀 Quick start in 60 seconds

### 1. Install (native installer)

Grab the latest release — all four installers are checksum-verified CI artifacts:

| OS | File |
|---|---|
| macOS (Apple Silicon) | [`LBAP_2.0.2_aarch64.dmg`](https://github.com/kimpearce888/local-browser-agent-platform/releases/download/v2.0.2/LBAP_2.0.2_aarch64.dmg) — 24.46 MB |
| Windows | [`LBAP_2.0.2_x64-setup.exe`](https://github.com/kimpearce888/local-browser-agent-platform/releases/download/v2.0.2/LBAP_2.0.2_x64-setup.exe) — 17.88 MB |
| Linux | [`LBAP_2.0.2_amd64.AppImage`](https://github.com/kimpearce888/local-browser-agent-platform/releases/download/v2.0.2/LBAP_2.0.2_amd64.AppImage) — 104.32 MB |
| Linux (deb) | [`LBAP_2.0.2_amd64.deb`](https://github.com/kimpearce888/local-browser-agent-platform/releases/download/v2.0.2/LBAP_2.0.2_amd64.deb) — 28.62 MB |

Launch the app — the control plane starts on `127.0.0.1` and the Studio opens. A local API key is minted on first boot and the Studio wires itself up automatically.

### 2. Or run from source

```bash
git clone https://github.com/kimpearce888/local-browser-agent-platform.git
cd local-browser-agent-platform
cargo run -p api-server --bin lbap-api-server   # control plane + Studio assets
```

Register your first provider (any OpenAI-compatible endpoint — fully local **Ollama / LM Studio / Unsloth Studio at $0**, or a hosted API) in **Configuration → Providers → Test & Qualify**, then type a task in the composer and press run.

### 3. Automate from the CLI

```bash
lbap runs create --task "Collect this week's invoices from the vendor portal" --model gpt-4o
lbap runs list
lbap sessions cost-cap <session-id> --json '{"maxCostUsd": 2.5}'
```

### 4. Or drive it from any MCP client

The MCP server exposes 24 tools over the same contract — `lbap_create_run`, `lbap_browser_action`, `lbap_session_fill_credential`, `lbap_list_sessions`, `lbap_share_create`, `lbap_resume` and more.

---

## 🏗️ Architecture

```mermaid
flowchart LR
    subgraph LOCAL["Your machine — fully local"]
        S["Studio UI<br/>React + Vite"] -->|"loopback HTTP"| A["Control plane<br/>Rust · axum · 115+ endpoints"]
        C["lbap CLI"] -->|"loopback + local key"| A
        M["MCP client"] -->|"24 tools"| A
        D["Desktop shell<br/>Tauri tray"] -->|"spawn + supervise"| A
        A -->|"unix socket + token"| W["Agent worker<br/>Python · uv-managed"]
        W -->|"CDP"| B["Chromium<br/>sandboxed profile"]
        A --> DB[("SQLite<br/>runs · sessions · vault")]
    end
    W -.->|"your API key, your choice"| LLM["Any OpenAI-compatible provider"]
```

**11 Rust crates, one Python worker, one UI.** The control plane (`crates/api-server`) owns storage (`crates/storage`), the browser runtime (`crates/browser-runtime`), agent orchestration (`crates/agent-runtime`), policy (`crates/policy-security`), secrets (`crates/secrets-vault`), workflows (`crates/workflow-engine`) and teams (`crates/teams`). Per-run Python workers (`python/host_worker`) are spawned over an authenticated unix socket and drive Chromium via CDP — one agent, one browser, fully isolated.

---

## 🔒 Security & privacy model

- **Loopback-only by default.** The control plane binds to `127.0.0.1`. No port-forward, no cloud relay, no telemetry — the zero-beacon property is *asserted in tests*.
- **Keyed API surface.** `/api/v1` is loopback-trusted; `/api/v4/*` requires `LBAP_API_KEY` (sent as `X-Browser-Use-API-Key`), with an explicit, audited `?key=` exception for media and share resources only.
- **Your keys stay yours.** Provider credentials live in the local encrypted vault; the app ships no provider keys of its own.
- **Canary redaction.** A synthetic canary secret is installed at boot; if it ever shows up in logs, recordings or exports, that's a build failure — not a bug report.
- **Reproducible installers.** The bundled `uv` sidecar is pinned (0.13.15) and its official SHA-256 is verified on every OS build; a mismatch fails the release.
- **Honest cost accounting.** LLM cost is computed from real usage; subsystem costs (search/browser/proxy) are reported as exactly `0.0` until they're real — never guessed.

---

## 📊 How LBAP compares (2026 landscape)

| | **LBAP** | Frameworks (Browser Use, Stagehand, Skyvern) | Cloud infra (Browserbase, Steel) | Consumer agents (Comet, Atlas) |
|---|---|---|---|---|
| Runs **entirely on your machine** | ✅ | ❌ (library only) | ❌ | ❌ |
| Full Studio UI included | ✅ | ❌ | dashboard only | ✅ (closed) |
| Native installers (dmg/exe/AppImage/deb) | ✅ | ❌ | ❌ | ✅ (closed) |
| HTTP + CLI + MCP on one contract | ✅ | SDK only | API only | ❌ |
| Your own provider keys | ✅ required | ✅ | ✅ | ❌ vendor-locked |
| Human takeover + approvals | ✅ | DIY | limited | partial |
| Data leaves your device | **never** | your config | always | always |
| License | Apache-2.0 | OSS | commercial | closed |

*Comparison sources and methodology: [docs/ROADMAP.md](docs/ROADMAP.md) — researched 2026-12-13.*

---

## 🧪 Quality you can verify, not trust

This repo treats "works on my machine" as a bug:

- **65/65 hostile browser-audit checks** — the audit boots the *real* stack (fixture LLM, Chromium, worker) and drives the real UI; takeover is verified server-side by recording the actual HTTP the agent's clicks produce.
- **19/19 keyed-server security battery** — cancel verbs, byte-exact file downloads, auth-gate behavior, CLI verbs, honest qualification — all against a live key-gated server.
- **5-job CI, 3-OS release builds** — every push runs fmt, clippy `-D warnings`, workspace tests, Python lint+tests, UI typecheck+tests, a zero-stub gate, and a desktop compile check.
- **A release gate that ships nothing broken** — install → smoke (version) → auth bootstrap → wipe → uninstall → hygiene: six steps, exit-code enforced.

Evidence: `docs/qa/e2e-proof/` · Audit: [docs/AUDIT.md](docs/AUDIT.md)

---

## ❓ FAQ

**Is LBAP a cloud service?**
No — deliberately. The control plane binds to loopback, storage is local SQLite, and provider calls go from your machine directly to the provider you configure. An opt-in remote-access mode is on the [roadmap](docs/ROADMAP.md#phase-4--ecosystem--reach), gated behind explicit consent.

**Which LLMs can drive the agent?**
Any OpenAI-compatible endpoint — hosted APIs or fully local runtimes (Ollama, LM Studio, Unsloth Studio, vLLM) at $0 model cost. Providers are registered, qualified (an honest reachability test), and attached per run.

**How is this different from Browser Use or Playwright MCP?**
Those are excellent *libraries* — LBAP is the *platform*: server, worker, Studio, desktop app, CLI, MCP, storage, vault, recordings and installers, all integrated and versioned together. You can even drive LBAP *through* an MCP client.

**Does it work fully offline?**
The platform runs offline; the agent needs an LLM endpoint. Point it at a local runtime (Ollama / LM Studio / Unsloth Studio) and the whole loop is offline.

**What are the current limitations?**
Tracked openly in the [code audit](docs/AUDIT.md) — the UI proxy contract mismatch (B1) found by the audit is **fixed as of v2.0.3** and now guarded by a UI⇄Rust route-contract test in CI, and search/browser/proxy cost lines are honestly zero until metered. No fakes, no stubs, no hidden "coming soon" behind working endpoints.

**Is there telemetry?**
None. The CI suite asserts the server log contains no beacons.

---

## 🗺️ Roadmap

Prioritized from a code audit + a live 2026 market study: **[docs/ROADMAP.md](docs/ROADMAP.md)** — Phase 1 closes every audit finding; Phase 2 completes cost metering; Phase 3 tackles local stealth/CAPTCHA resilience; Phase 4 adds ecosystem reach (skills marketplace, opt-in remote access, recorder→workflow replay).

## 🤝 Contributing

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace && (cd python && uv sync --frozen && uv run pytest)
cd ui && npm install && npm run typecheck && npm run test
```

CI enforces all of the above plus the zero-stub gate on every pull request.

## 📜 License

Apache-2.0 — see [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md) for the full dependency attribution (406 packages, regenerated deterministically from `cargo metadata`).

---

<div align="center">

**Your agents. Your browser. Your machine.**

[⬇️ Download v2.0.2](https://github.com/kimpearce888/local-browser-agent-platform/releases/tag/v2.0.2) · [⭐ Star the repo](https://github.com/kimpearce888/local-browser-agent-platform) · [🐛 Report an issue](https://github.com/kimpearce888/local-browser-agent-platform/issues)

</div>
