# LBAP Code-Only Audit — 2026-12-13

**Scope:** only the code that makes the program (`crates/`, `apps/desktop`, `python/host_worker`, `ui/src`, `workflows`, `packaging`, `tests/e2e`) at `origin/main` `7477c51` (v2.0.2). Docs, specs, memory files and claims were treated as **non-authoritative**; every verdict below was traced in code, and runtime behavior is evidenced by the repo's committed proof artifacts (`docs/qa/e2e-proof/audit_data.json` 65/65, `m13_keyed_data.json` 19/19, `gates-battery.log`, release-gate runs, and the published v2.0.2 installers).

**Surface sizes:** 11 Rust crates (~57.5k LOC) · desktop Tauri shell (248 LOC) · Python agent worker (30 files, ~4.6k LOC, 15 test files) · React Studio UI (16 files, ~4.2k LOC, 11 tests) · 2 CI workflows · 115+ HTTP endpoints.

---

## 1. Feature inventory — VERIFIED WORKING

Every row is a full wiring chain: client (UI/CLI/MCP) → HTTP route → handler → store/engine, with runtime proof where marked.

| # | Feature | Chain (verified in code) | Runtime proof |
|---|---------|--------------------------|---------------|
| 1 | **Control-plane API server** (`lbap-api-server`) | axum router in `api-server/src/queries.rs:199-209` merging 12 sub-routers; `/healthz`, `/api/v1/meta` | release-gate step 3; keyed battery K1 |
| 2 | **Dual-auth model** | loopback-trusted `/api/v1`; `LBAP_API_KEY` gate on `/api/v4/*` + share/media `?key=` exception (`auth.rs`) | 8/8 auth unit tests; battery K1 (401 unauth / 200 keyed) |
| 3 | **Local API key** | `GET /api/v1/local-api-key`, `/rotate`; boot-minted, Studio seeds itself (`ui/src/api.ts`) | K1: minted `buse_…` key; CLI loopback resolution test |
| 4 | **Provider registry + qualification** | `/api/v1/providers` CRUD, `/{id}/qualify`, `/providers/models`; persists `reachable` honestly | keyed battery K5 (dead endpoint → `reachable:false`); audit S2 |
| 5 | **Agent runs** | `POST/GET /api/v4/runs`, `/{id}`, `/status`, `/events`, `/cancel` (POST verb), `/attachments` | K4 (cancel 200 + durable `cancelled`; legacy PATCH → 405) |
| 6 | **Session lifecycle** | `sessions` CRUD + `cost`, `cost-cap` PATCH, `purge`, `compact`, `queue`(+`/{message_id}`), `timeline` | CLI integration tests; K6 (`cost-cap` PATCH) |
| 7 | **Browser sessions** | `/api/v4/browsers` create/stop/delete, `/{id}/downloads`, `/{id}/proxy` GET/PATCH | audit S4/S9; CLI browsers tests |
| 8 | **Agent execution chain** | `runner.rs` spawns `uv run host_worker.worker` over `agent-runtime::ipc_server` unix socket + token file; worker gets `cdp_url`, drives Chromium through `browser-runtime` CDP multiplexer | hostile audit 65/65 (real fixture LLM, real Chromium, zero console errors) |
| 9 | **Live viewer / screencast** | `/api/v1/viewer/{session}/live` + `/stream` (loopback WebSocket canvas) | audit S6 (>20 unique colors, non-blank) |
| 10 | **Human takeover / handoff** | `challenge.rs` detect/handoff/solve + worker `human_handoff_requested` + UI takeover actions | audit S7 (server-side fixture records real click + inserted email) |
| 11 | **Workspaces + files** | workspaces CRUD, files upload/download (header AND `?key=`), `archive.zip`, `size` | K2/K3 (byte-exact upload→download→zip extract) |
| 12 | **Recordings** | `/api/v4/recordings/{session}/har`, `/har-summary`, `/video` | audit S6 (real H.264 MP4, HAR w/ zero canary leaks) |
| 13 | **Secrets vault** | `secrets` CRUD + `/import`; `secrets-vault` crate wired in `secrets.rs`, `integrations_oauth.rs`; boot canary redaction (`canary_boot.rs`, `lib.rs:110`) | redaction unit tests; gate hygiene |
| 14 | **Domain credential fill** | `POST /api/v4/sessions/{id}/fill-credential` (`secrets.rs:363`) | unit tests; **no client yet** (see §4) |
| 15 | **Workflows** | `workflow-engine` crate (`engine`, `repair`, `StepRunner`) wired in `workflows.rs`; CRUD + `execute` + `repair` + `versions/{v}` | CLI/MCP list+execute paths; keyed battery K6 |
| 16 | **Agent teams** | `teams` crate (`handoff`, `slots`, `spec`) wired in `teams.rs`; CRUD + `execute` + `handoffs` + `tick` + task `start/complete/fail` | keyed battery K6 |
| 17 | **Schedules** | `schedules.rs` CRUD + `/enable` + `/next-fire-times`; cron\|interval\|webhook specs with skip-overlap; **in-process ticker** (`lib.rs:356-380`, 30 s pass via `tick_once`, per-pass audit id, honest failure logging); external `POST /api/v4/scheduler/tick` also available | unit test `tick_fires_due_interval_and_respects_skip_overlap`; UI schedules management |
| 18 | **Webhooks + inbound triggers** | `webhooks` CRUD + `/test` + `/deliveries`; inbound `POST /api/v4/hooks/{token}` → `executions` (+ `/resume`) | UI api.ts webhooks/executions wiring |
| 19 | **Approvals** | `approvals` list + `/grant`, `/deny`, `/consume`; UI approvals panel | audit S5 (approval flow in run) |
| 20 | **Integrations (OAuth)** | `integrations` registry + `/categories` + per-provider `authorize/callback/disconnect/refresh/status`; `integrations_oauth.rs` + vault | keyed battery K6 (`integrations get` → real `disconnected` state) |
| 21 | **Profiles** | v1 + v4 CRUD; UI configuration | CLI tests; audit |
| 22 | **Network policies** | `network-policies` CRUD | CLI tests (PoliciesCmd) |
| 23 | **Browser extensions** | `extensions` CRUD, zip upload w/ SHA-256 pin (`registries.rs:205`) | CLI ExtensionsCmd |
| 24 | **Stealth profile** | `/api/v4/stealth` GET/PUT; UI | UI api.ts |
| 25 | **Skills** | `/api/v1/skills` CRUD + `/{name}`; worker `skills.py` | CLI SkillsCmd; MCP 4 skill tools; audit |
| 26 | **Feedback sink** | `POST /api/v4/feedback` local durable sink | CLI FeedbackCmd |
| 27 | **Share links** | `sessions/{id}/share` + public `share/{token}` + `share/{token}/session` | audit S8 (capability URL; token=credential) |
| 28 | **MCP server** | `mcp-cli/src/mcp.rs`: rmcp streamable server, **23 tools** (`lbap_list_runs` … `lbap_resume`), CLI-dispatch, MRTR resume, key resolution (D4) | `mcp_e2e.rs` integration test; keyed K6 |
| 29 | **CLI** (`lbap`) | runs, sessions (cost/cost-cap/compact/purge/queue/share), browsers, workspaces, profiles, extensions, policies, workflows, teams, integrations, skills, models, diagnostics, agents, local-api-key, feedback, challenge | 4/4 CLI-vs-keyed-server integration tests; battery |
| 30 | **Desktop shell** | Tauri: control-plane spawn w/ port fallback, bundled uv sidecar env (D3), tray (open/quit), clean quit | v2.0.2 dmg/nsis/AppImage/deb installers 3/3 GREEN; release-gate wipe/uninstall |
| 31 | **Studio UI** | 6 hash routes: home composer, agents studio (Inspector: timeline/files/share/viewer), browsers, history, usage, configuration; QuickAccess modals | 11/11 vitest; typecheck+build; audit walkthrough |
| 32 | **Packaging & release** | `release_gate.py` 6 steps; tauri-action 3-OS build; uv 0.13.15 sidecar SHA-256-verified on every OS | gate EXIT=0; run 49040289653 3/3; 4 assets >5 MB |

## 2. Runtime-verified evidence (committed in-repo)

- `docs/qa/e2e-proof/audit_data.json` — hostile browser audit: **65/65 checks PASS**, zero console/page errors, zero unexpected 4xx/5xx.
- `docs/qa/e2e-proof/m13_keyed_data.json` — keyed-server battery: **19/19**.
- `docs/qa/e2e-proof/gates-battery.log` — fmt/clippy/workspace-tests/ruff/ui suite/agent_status: 6/6.
- `packaging/release_gate.py` — install → smoke (version) → bootstrap+auth → wipe → uninstall → hygiene: 6/6.
- GitHub Actions: CI 5/5 GREEN at `1fdb9a2`; release 3/3 OS GREEN on tag `v2.0.2`; published `LBAP_2.0.2_*` dmg 24.46 MB / exe 17.88 MB / AppImage 104.32 MB / deb 28.62 MB.

## 3. PARTIALLY BUILT (honest by design, visible in code)

| Item | Code evidence | What's missing |
|---|---|---|
| **Cost model: only LLM cost is real** | `v4.rs:1044-1053` — `searchCostUsd/browserCostUsd/proxyCostUsd` honestly hardcoded `0.0` ("subsystems … arrive later") | usage-based metering for search/browser/proxy subsystems |
| **Payments (`stripe-link`)** | `v4b.rs:2946` returns the true local state ("no stripe link configured") | wallet/billing feature itself (endpoint honestly reports absence) |
| **Credential fill has no client** | route exists (`secrets.rs:363`), unit-tested; zero call sites in UI/CLI/MCP | expose in Studio/CLI/MCP so the domain-bound fill is reachable |
| **ZDR endpoints backend-only** | `/api/v1/zdr/status`, `/zdr/maintenance` registered; zero consumers | UI/CLI surface for zero-data-retention maintenance |
| **Challenge external solver optional** | `challenge.rs` dispatches to an optional solver | a default solver integration |
| **Desktop = pure shell** | `apps/desktop/src/lib.rs` — 0 tauri commands; everything via loopback HTTP | deep native integrations (dock badges, notifications) if desired |

## 4. NOT WIRED / BROKEN (defects this audit found)

| # | Finding | Evidence | Impact |
|---|---|---|---|
| **B1** | **UI proxy CRUD points at non-existent routes**: UI calls `GET/POST /api/v4/proxies`, `DELETE /api/v4/proxies/{id}`, `POST /api/v4/proxies/{id}/health` (`ui/src/api.ts:267-273`); backend serves ONLY `/api/v4/proxies/providers`, `/providers/{provider_id}` (PATCH/DELETE), `/providers/{provider_id}/health` (`v4.rs:202-211`) | grep: zero `.route(` lines match plain `/proxies` | the Configuration → Proxies panel 404s on list/create/delete/health; **fix: align UI to the provider routes (or add the CRUD aliases)** — **FIXED in v2.0.3**: UI repointed to the provider routes (list reads `items`, health POSTs `{}` for the Json extractor), verified by `scripts/route_contract.py` (61 UI routes, 0 missing) and the e2e proxy CRUD check |
| **B2** | **`core/` empty leftover directory** at repo root | `ls core/` empty | cosmetic; remove — **FIXED in v2.0.3** (169 MB untracked coredump deleted; it was never in git) |
| **B3** | **Stale route-table doc-comments** | `v4.rs:13-14` still says "share is 501 until M2-07; browser proxy updates are 501 until M2-06" — both are implemented | documentation drift only — **FIXED in v2.0.3** (comment now states both are implemented; `stripe-link`/`authorize` 501 wording kept, still true) |

**Explicit non-findings (checked, clean):** no orphan UI components (all 6 views + Inspector/overlay/modals imported), no dead binaries (4 shipped: `lbap-api-server`, `lbap`, `mcp-cli`, desktop), no fixture routes in the production router (fixture UUIDs are test-only), `#[allow(dead_code)]` / `todo!()` / `unimplemented!()` zero in production paths, zero-stub gate green.

## 5. TODO list generated from this audit

Priority-ordered, each traceable to a finding above:

1. **[P0] Fix B1 — proxy UI↔API contract**: repoint `ui/src/api.ts` proxy functions to `/api/v4/proxies/providers` (and provider-scoped health/delete), then add a vitest asserting the exact paths. *Blocks the Proxies panel.* — **DONE v2.0.3** (repointed + `scripts/route_contract.py` contract guard wired into the CI `agent-hygiene` job).
2. **[P1] Expose `fill-credential`**: add a CLI verb + MCP tool (`lbap_session_fill_credential`) and a Studio takeover-adjacent action; keep domain-binding rules. — **DONE v2.0.3** (`lbap sessions fill-credential --secret-id …`, MCP tool `lbap_session_fill_credential`, Studio Browser pane "Fill credential" popover; vault values never reach CLI/MCP/UI output).
3. **[P2] Cost model completion**: wire search/browser/proxy usage into `searchCostUsd/browserCostUsd/proxyCostUsd` (data already flows through usage totals; keep `0.0` only when truly unused). *(still open — future release)*
4. **[P2] ZDR surface**: decide — either add Configuration-section controls calling `/api/v1/zdr/*`, or remove the routes from the public contract. — **DONE v2.0.3** (Diagnostics tab: ZDR status card + "Run maintenance" button).
5. **[P2] Payments decision**: either implement wallet linking behind `stripe-link` or rename the endpoint/response to `walletStatus` to stop implying Stripe integration. — **DECIDED v2.0.3**: keep `stripe-link` untouched — it is part of the vendored Cloud V4 compat contract asserted by `tests/v4_compat.rs` ("get /stripe-link"); it reports honest local state (nothing connected).
6. **[P3] Hygiene**: delete empty `core/`; refresh stale doc-comments in `v4.rs:13-14`; add a routing-contract test that parses all `api.ts` paths and asserts each exists in the Rust router (would have caught B1 mechanically). — **DONE v2.0.3** (all three; the contract test runs in CI).
7. **[P3] Default challenge solver**: bundle a no-op/automated solver profile so `handoff` isn't the only resolution path out of the box. *(still open — future release)*

---

*Audit method: 12 targeted code sweeps (route registry, raw path strings, UI api layer, CLI subcommands + called paths, MCP tool specs, worker modules, desktop shell, stub/dead-code markers, orphan-import checks, fixture-route containment, cost-model read, desktop/Docker inventory) over commit `7477c51`. No claim above comes from docs or memory — each cites a file:line or a committed proof artifact.*
