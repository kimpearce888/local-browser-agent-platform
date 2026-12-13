# LBAP Roadmap — market comparison & positioning (2026-12-13)

Built from live research (search + source reads on 2026-12-13; every claim below links a source) plus the code-only audit in [`docs/AUDIT.md`](AUDIT.md). Nothing here is from memory.

## 1. The 2026 browser-agent landscape

Third-party comparisons place every product in one of four categories ([firecrawl.dev/blog/best-browser-agents](https://www.firecrawl.dev/blog/best-browser-agents), [simular.ai/alternatives/cloud-browsers-for-ai-agents](https://www.simular.ai/alternatives/cloud-browsers-for-ai-agents)):

| Category | Products | Pricing (as reported) | What they sell |
|---|---|---|---|
| **Open-source frameworks / SDKs** | [Browser Use](https://browser-use.com) (Python, MIT), [Stagehand](https://www.firecrawl.dev/blog/best-browser-agents) (TS, act/extract/observe over Playwright), [Skyvern](https://www.skyvern.com) (~23.3k GitHub stars, visual no-code + CV), [Agent Browser](https://github.com/oss-invisible/playwright_mcp/wiki/agent-browser-alternatives) (Rust CLI, a11y-tree refs), [Playwright MCP](https://kanopylabs.com/blog/browser-use-vs-playwright-mcp-vs-stagehand) | free + your LLM costs | a library — **you build** the server, UI, storage, auth, packaging |
| **Cloud browser infra** | [Browserbase](https://www.browserbase.com) ($20/mo+), [Browser Use Cloud](https://browser-use.com/posts/best-browser-infrastructure-for-ai-agents) ($0.06/browser-hour, $0/mo base, $5/GB proxy), [Steel](https://www.simular.ai/alternatives/cloud-browsers-for-ai-agents) ($250/mo Scale, self-hostable core), Hyperbrowser ($0.10/hr) | metered | remote browsers, stealth, CAPTCHA solving ($3/1k), proxies |
| **Consumer AI browsers / agents** | [Perplexity Comet](https://phibrowser.com/news/best-ai-browsers-2026) (Assistant free tier; full assistant unlocks on Pro ~$20/mo), ChatGPT Atlas (shut down Aug 9 2026; Agent Mode was removed Aug 2026), Opera Neon ($19.90/mo), Dia (Atlassian), OpenAI Operator ([shut down Aug 31 2025, absorbed into ChatGPT Agent](https://openai.com/index/introducing-operator)) | subscription | closed, hosted, everyday browsing assistant |
| **Assistant platforms with computer use** | [Claude Cowork](https://claude.com/product/cowork) (GA Apr 2026; [built-in browser Aug 26 2026](https://thenewstack.io/claude-built-in-browser-cowork); [desktop/Enterprise computer use Nov 20 2026](https://cellcog.ai/blog/claude-computer-use-team-enterprise)), Claude computer-use API ([docs](https://platform.claude.com/docs/en/agents-and-tools/tool-use/computer-use-tool)) | plan-gated | model-provider-bound screen control |

**The gap LBAP occupies:** none of the above ships *all* of these together — (1) a complete local control plane (server + agent worker + Studio UI), (2) a native desktop app with native installers, (3) CLI **and** MCP **and** HTTP API on one contract, (4) loopback-only security with your own provider keys, (5) real file workspaces with byte-exact download/zip, (6) recordings + share links + secrets vault on-device. Frameworks stop at the library; cloud infra runs in someone else's datacenter; consumer agents are closed and subscription-gated.

**Positioning — local LLMs first:** LBAP is built to be driven by fully local model runtimes — **LM Studio, Unsloth Studio or Ollama at $0 model cost** — so the entire loop (agent + browser + storage + secrets) runs on your machine with zero recurring fees. Hosted provider keys are optional, never required: the honest provider-qualification flow treats a local endpoint as a first-class citizen, which is exactly the cost story the metered cloud tier cannot follow.

## 2. Where LBAP already matches or beats the market

| Capability | Market norm | LBAP today (code-verified) |
|---|---|---|
| Agent drives a real browser (screencast, takeover) | cloud infra or closed apps | ✅ CDP multiplexer + live viewer + human takeover (audit S6/S7) |
| Sessions, runs, cost tracking, approvals | cloud dashboards | ✅ local Studio (runs/sessions/costs/approvals wired) |
| MCP tool access | Skyvern MCP, Playwright MCP, Firecrawl MCP | ✅ 24 tools (incl. `lbap_session_fill_credential`), CLI-dispatch, MRTR resume |
| CLI automation | Agent Browser (Rust CLI) | ✅ `lbap` with ~17 command groups + loopback key resolution |
| Share/collaboration | cloud-only | ✅ capability-URL share links, token-as-credential |
| Packaging | DIY (pip install / docker) | ✅ dmg / NSIS / AppImage / deb, 3-OS CI, SHA-256-verified sidecar |
| Data residency | "self-host" = your server, still networked | ✅ loopback-only by default; keyed v4 gate; ZDR endpoints staged |

## 3. Gaps vs the market → roadmap

### Phase 1 — Close the audit gaps (P0/P1, from AUDIT.md)
1. ~~Fix the proxy UI↔API contract mismatch (B1) — Proxies panel is dead against `/api/v4/proxies/providers`.~~ **SHIPPED v2.0.3** (UI repointed to the provider routes; e2e CRUD check added).
2. ~~Expose `fill-credential` via CLI/MCP/Studio — Skyvern sells "automate logins" as a headline; the plumbing already exists.~~ **SHIPPED v2.0.3** (`lbap sessions fill-credential`, MCP `lbap_session_fill_credential`, Browser-pane "Fill credential" popover).
3. ~~Add a routing-contract test (UI `api.ts` paths ⇄ Rust router) so API drift can't silently break the UI again.~~ **SHIPPED v2.0.3** (`scripts/route_contract.py`, 61 UI routes, runs in the CI `agent-hygiene` job).
4. Cost-model completion groundwork: wire the real usage into the honestly-zero cost fields (see AUDIT.md §3).

### Phase 2 — Cost & operations parity
5. Real search/browser/proxy cost metering (fields exist, honestly zero today) — competitors bill per browser-hour ($0.06) and per page; LBAP can show *true* local cost instead.
6. ~~ZDR/maintenance surface in Configuration; drop or implement `stripe-link`.~~ **SHIPPED v2.0.3**: ZDR status + "Run maintenance" live in Configuration → Diagnostics (`/api/v1/zdr/*`). `stripe-link` **kept**: it is part of the vendored Cloud V4 compat contract asserted by `tests/v4_compat.rs` and reports honest local state (nothing connected).
7. Token/cost dashboard upgrades (per-run breakdown like browser-use's "11¢/task" framing).

### Phase 3 — Stealth, CAPTCHA & resilience (the cloud-infra moat, done locally)
8. Local stealth profile tuning (UA/font/Webrtc hints) — market sells this at $0.06/hr; local is a differentiator.
9. CAPTCHA story: human-handoff already works; add an optional solver hook (challenge solver endpoint exists).
10. ~~Proxy-chain health checks surfaced in UI (backend exists: `/proxies/providers/{id}/health`).~~ **SHIPPED v2.0.3**: the Proxies & Stealth tab health-checks providers against the real registry (B1 fixed).

### Phase 4 — Ecosystem & reach
11. Skills marketplace/import (Skills CRUD + zip pinning already exist; add discovery + share format).
12. Remote-access mode (opt-in TLS + auth for non-loopback) — the one thing cloud competitors have that pure loopback can't: "start at your desk, check from your phone" (Cowork's pitch). Ship as explicit, consent-gated opt-in.
13. Recorder → workflow replay builder (Skyvern's visual builder is the benchmark; LBAP has recordings + HAR + workflows — connect them).
14. Evals & regression harness for agent tasks (publish scores like the kanopylabs comparison does).

### Anti-roadmap (deliberately not building)
- Metered cloud billing, hosted browser pools, ad-style "credits" — contradicts the local-first, no-vendor-lock-in thesis.
- A closed subscription app — the open contract (HTTP + CLI + MCP) is the moat.

## 4. Positioning statement

> **LBAP is the open, local-first browser-agent platform: a full agent studio — server, worker, desktop app, CLI, MCP — that runs entirely on your machine, uses your own model keys, and never sends your data anywhere. Frameworks give you a library; clouds give you someone else's computer; LBAP gives you the whole platform on yours.**

### Sources consulted (opened 2026-12-13)
- https://www.firecrawl.dev/blog/best-browser-agents (deep read: 11-product comparison table)
- https://www.simular.ai/alternatives/cloud-browsers-for-ai-agents · https://www.simular.ai/alternatives/best-ai-browsers · https://www.simular.ai/alternatives/browser-automation-tools
- https://browser-use.com/posts/best-browser-infrastructure-for-ai-agents · https://browser-use.com/comparisons/best-web-agents · https://www.tinyfish.ai/blog/best-cloud-browsers-for-ai-agents · https://mastra.ai/articles/best-ai-agent-browser-infrastructure-platforms · https://www.kernel.sh/ai-library/best-browsers-for-ai-agents-2026-10
- https://www.skyvern.com · https://www.skyvern.com/blog/skyvern-mcp-vs-browserbase · https://www.browserbase.com · https://www.opensourcealternatives.to/item/browser-use
- https://openai.com/index/introducing-operator · https://openai.com/index/introducing-chatgpt-agent · https://presenc.ai/research/openai-operator-update-tracker-2026 · https://www.rzlt.io/blog/chatgpt-agent-mode-for-marketing-teams-what-replaced-it-and-10-workflo
- https://claude.com/product/cowork · https://thenewstack.io/claude-built-in-browser-cowork · https://www.engadget.com/ai/claude-code-and-cowork-can-now-use-your-computer-210000126.html · https://cellcog.ai/blog/claude-computer-use-team-enterprise · https://platform.claude.com/docs/en/agents-and-tools/tool-use/computer-use-tool
- https://phibrowser.com/news/best-ai-browsers-2026 · https://www.humansecurity.com/learn/blog/chatgpt-atlas-vs-perplexity-comet-agentic-browsers · https://go9x.com/blog/best-ai-browser
- https://kanopylabs.com/blog/browser-use-vs-playwright-mcp-vs-stagehand · https://lite.ego.app/article/playwright-mcp-vs-browser-use · https://bug0.com/blog/playwright-mcp-servers-ai-testing · https://github.com/oss-invisible/playwright_mcp/wiki/agent-browser-alternatives · https://gist.github.com/kevinmichaelchen/9d77b8a681238cc45297dff969686175 · https://resources.rework.com/tools/ai-agents/best-ai-browser-agents-2026
