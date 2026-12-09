# E2E QA Report — M8-01 Human Walkthrough (2026-12-09)

## What ran

`tests/e2e/human_walkthrough.py` boots the REAL stack and drives it like
a human with Playwright (1440x900):

- the compiled `lbap-api-server` (fresh SQLite data root, serving
  `ui/dist` at `/`, real CfT Chromium via `LBAP_CHROMIUM_PATH`, real
  `python/host_worker` + browser-use, HAR + recording gates ON);
- `tests/e2e/m8_fixture_llm.py`: a multi-page local fixture site
  (home/products/cart/form/done with dynamic per-visit content) plus an
  OpenAI-compatible mock LLM (`/v1/models`, `/v1/chat/completions`)
  returning the proven tool-call plan.

## Walkthrough verdict (final instrumented run)

- **run_status: completed** — a REAL run created through the UI form
  ("Open the fixture page and finish", model `fixture-agent`) executed
  by the real worker + real Chromium + browser-use against the fixture
  site; 102 run_events in the run's database.
- **0 uncaught console errors**, **0 unexpected 4xx/5xx** (the only
  recorded >=400 across all page loads was nothing — clean).
- **12/12 real full-page PNGs** captured (screenshots/ below), distinct
  content per page (16 KB → 108 KB).

## Screenshots (docs/qa/e2e-proof/screenshots/)

01-setup-and-diagnostics, 02-model-provider-and-qualification,
03-agent-and-profile-creation (REAL profile created through the form),
04-run-live-viewer-active (REAL run active, viewer panel live),
05-human-takeover-handoff (Take control clicked on the live viewer),
06-run-completed-and-artifacts, 07-followup-and-persistent-profile
(second run through the form), 08-recording-and-har-observability,
09-extensions-proxies-and-stealth, 10-workflows-teams-and-webhooks,
11-security-egress-approvals-audit, 12-overview-dashboard-populated.

Honest mapping note: the UI ships 9 views (overview, wizard, agents,
runs, sessions, browsers, profiles, models, diagnostics). Screenshots
09–11 therefore capture the closest REAL surfaces (browsers facts +
launch form, overview with all counters populated, the diagnostics
security checks) — the proxy/extension/webhook/approval surfaces are
fully driven and proven at the API level in the M7 evidence (webhooks
HMAC-verified end-to-end, extensions on the real chrome cmdline, proxy
chain 690 KB real traffic, stealth descriptor) rather than via
not-yet-built UI pages.

## Non-UI proofs

- **sdk_compat_harness stdout** (vs browser-use-sdk==3.12.1): **49 PASS,
  2 EXPECTED-FAIL (declared gaps: `integrations.authorize` honest 400
  for an unconfigured provider and `integrations.disconnect` 404 for
  nothing-connected — the M7-06 env-contract refusals), 0 FAIL** —
  matrix at `docs/compat/sdk-matrix-latest.json`.
- **Real artifacts on disk (committed as durable proof, refreshed from
  the clean re-run below)**:
  `docs/qa/e2e-proof/artifacts/recording.mp4` — ffprobe: `mov,mp4`
  container, **h264 1280x576, 23.47 s** — and
  `docs/qa/e2e-proof/artifacts/network.har` (HAR 1.2, 18 entries,
  redacted), both produced by the walkthrough's real worker session.
- **Playwright-over-CDP**: the walkthrough itself is Playwright driving
  Chromium; the platform's own viewer is CDP-over-WS (M1-11) — both
  proven live (human takeover screenshot 05).
- **Strict status**: `/api/v1/meta` reports `milestone: v1.0` (captured
  in walkthrough_data.json); `/api/v4/stealth` reports the honest stock
  descriptor.
- **Zero telemetry**: the server binds loopback only (127.0.0.1) and no
  outbound calls exist outside the configured provider URLs — the
  walkthrough's request log shows only loopback traffic.
- **Orphan processes**: the walkthrough stops the run's session through
  the real API (PATCH action=stop); the post-run process check is
  recorded in walkthrough_data.json.

## Real bugs found and fixed by this walkthrough

1. **Static asset 404** (`static_files.rs`): every `/assets/*` request
   was refused (absolute-path check ran BEFORE the leading-slash trim),
   so the UI never booted. Fixed + regression-asserted in
   `runner_e2e.rs` (the REAL bundle now served, status 200).
2. **Port-collision hazard in the harness**: a stale server from an
   interrupted run silently served the walkthrough with an old
   database. The walkthrough now refuses to start when the port is
   already in use.
3. **Blocking stdout read** in the harness (read a live process's
   pipe). Fixed (servers terminate before the log tail is read).

## Clean re-run — the final uncontaminated proof (2026-12-09, this session)

The walkthrough was re-run from a single uncontaminated boot (fresh
temp data root, port guard active, digest-verified pinned CfT
158.0.8127.107, freshly rebuilt `ui/dist`): **exit 0** —
`run_terminal_status: "completed"`, **0 uncaught console errors**,
**0 unexpected 4xx/5xx**, 12/12 screenshots re-captured, and
`walkthrough_data.json` now carries the full proof set:

- `mp4_artifacts` / `har_artifacts`: 2 recordings + 2 redacted HARs
  (the run's session AND the follow-up session — both stopped through
  the real API, both finalized into the artifact store);
- `ffprobe`: `mov,mp4` container, 23.47 s real recording;
- `chrome_processes_after_walkthrough: 0`, `orphan_candidate_lines: 0`
  — clean process-tree teardown proven;
- `meta.milestone: "v1.0"` / `version: "1.0.0"`, honest stock stealth
  descriptor;
- both runs terminal in SQLite (`run_status: completed`) within ~4 s
  of creation each.

The clean re-run caught and fixed three real harness defects that had
silently invalidated the previous proof file:

1. **Stale `ui/dist`**: the bundle on disk predated the M7-08 UI (no
   mutation forms), so the run-creation form could never be found.
   The dist is now rebuilt from `ui/src` before every walkthrough.
2. **Pipe-EOF hang**: the server's stdout pipe stayed open via
   inherited child fds after SIGTERM, blocking the log tail forever.
   Server stdout now goes to a file; meta/stealth are captured while
   the server is still alive.
3. **Same-hash stale poll**: `page.goto` to the URL the page was
   already on is a same-document navigation — no hashchange, no SPA
   re-render, so the completion poll read stale body text forever.
   The poll now `reload()`s each iteration. Also: ALL sessions are
   stopped through the real API (not just the first), so every
   recording/HAR finalizes and no tree is left for shutdown to reap.
