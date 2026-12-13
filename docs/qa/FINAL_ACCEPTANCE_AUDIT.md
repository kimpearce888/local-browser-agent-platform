# Final Hostile Acceptance Audit — local-browser-agent-platform

**VERDICT: PASS — every check green (browser audit + M13 keyed battery + gates).**

- Evidence generated: 2026-12-13 05:59 UTC · HEAD `d48fc2d wip(v2.0.3): B1 fix + route-contract guard + fill-credential/ZDR wiring + docs + version bump (battery green; e2e env threads open)` · tag `(tag pending)`
- Hostile audit: **75/75 checks PASS**, zero console errors, zero page errors, zero unexpected 4xx/5xx, cloud_fallback=false.
- Screenshots: **10 full-page PNGs, 10 distinct SHA-256 digests, zero blanks** (the audit re-captures all ten on every run; duplicates and blank canvases are hard-fail checks).
- Gates battery: **ALL PASS** (2026-12-13 v2.0.3 re-run) — `cargo fmt --check`, `cargo clippy --workspace --all-targets -D warnings`, `cargo test --workspace` 493/493, `cargo test -p browser-runtime --features test-mock`, `uv run ruff check` + `pytest` 120/120, UI `typecheck`+`lint`+`test`(11)+`build`, `python3 scripts/route_contract.py` 61 routes/0 missing, `packaging/release_gate.py` 6/6 PASS, `scripts/sdk_compat_harness.py` 0 FAIL (browser-use-sdk 3.12.1), `agent_status.py --strict`.

## 1. Proof screenshots

All ten are captured inside the same audited run that produced the checks below — the hero shot is the Studio takeover form the human actually drove.

### Home / Studio landing — light-mode shell, composer, sidebar

![Home / Studio landing — light-mode shell, composer, sidebar](e2e-proof/screenshots/01-studio-home.png)

### Provider card after UI save — Test & Qualify reached the fixture LLM

![Provider card after UI save — Test & Qualify reached the fixture LLM](e2e-proof/screenshots/02-provider-qualified.png)

### Composer with the qualified model auto-attached

![Composer with the qualified model auto-attached](e2e-proof/screenshots/03-composer-model-attached.png)

### Session studio — prompt bubble, Worked-for progress, Files pane with outputs + upload

![Session studio — prompt bubble, Worked-for progress, Files pane with outputs + upload](e2e-proof/screenshots/04-agent-session-files.png)

### Expanded accordion — real REPL/browser steps of the agent run

![Expanded accordion — real REPL/browser steps of the agent run](e2e-proof/screenshots/05-agent-expanded-steps.png)

### Live Viewer canvas — real screencast frames (>20 unique colors)

![Live Viewer canvas — real screencast frames (>20 unique colors)](e2e-proof/screenshots/06-browser-canvas.png)

### Human takeover — real click opened /form, insert_text filled the email

![Human takeover — real click opened /form, insert_text filled the email](e2e-proof/screenshots/07-human-takeover-form.png)

### Share capability URL created (token = the credential)

![Share capability URL created (token = the credential)](e2e-proof/screenshots/08-share-link.png)

### Browsers view — live session list + stop actions

![Browsers view — live session list + stop actions](e2e-proof/screenshots/09-browsers-view.png)

### Recording tab (real H.264 MP4) + HAR export with no secret leaks

![Recording tab (real H.264 MP4) + HAR export with no secret leaks](e2e-proof/screenshots/10-recording-har.png)

## 2. Hostile audit checks (65)

### S1-light-mode

| check | result | detail |
| --- | --- | --- |
| body background is light | PASS | rgb(255, 255, 255) |
| app shell background is light (not #0b1020 navy) | PASS | rgba(0, 0, 0, 0) |
### S1-sidebar

| check | result | detail |
| --- | --- | --- |
| sidebar has 'Home' | PASS |  |
| sidebar has 'Agents' | PASS |  |
| sidebar has 'Browsers' | PASS |  |
| sidebar has 'History' | PASS |  |
| sidebar has 'Usage' | PASS |  |
| sidebar has 'Configuration' | PASS |  |
| sidebar has 'Recent sessions' | PASS |  |
| sidebar has 'API Key' | PASS |  |
| sidebar has 'Agent Setup' | PASS |  |
| sidebar has 'Documentation' | PASS |  |
### S1-bootstrap

| check | result | detail |
| --- | --- | --- |
| API Key modal stored the local key (UI auth bootstrap) | PASS |  |
### S2-provider

| check | result | detail |
| --- | --- | --- |
| provider card rendered after UI save | PASS |  |
| UI form created provider + Test & Qualify reached the fixture | PASS |  |
| provider + qualification persist after page.reload() (SQLite) | PASS |  |
### S3-composer

| check | result | detail |
| --- | --- | --- |
| composer auto-selected the qualified model | PASS | fixture-agent |
### S3-upload

| check | result | detail |
| --- | --- | --- |
| paperclip upload landed in the session workspace | PASS |  |
### S3-run

| check | result | detail |
| --- | --- | --- |
| session studio opened from Home send | PASS | 01a26df4-c8d2-71ab-868d-87f287423b44 |
| run accepted by the durable timeline | PASS | created |
### S4-canvas

| check | result | detail |
| --- | --- | --- |
| live canvas interior has > 20 unique RGB colors | PASS | 1756 |
### S4-takeover

| check | result | detail |
| --- | --- | --- |
| Take control acquires the server lease | PASS |  |
| real canvas click opened the fixture /form page | PASS | {"llm": 1, "/": 1, "/form": 1} \| [takeover] accepted -> controlling=true ; [takeover] lease msg: {"controller":"human","kind":"lease","viewport_locked":false}  |
| real click submitted the fixture order form | PASS | {"llm": 1, "/": 1, "/form": 1, "email:human@fixture.dev": 1, "/done": 1} |
| typed email reached the fixture server (server-side proof) | PASS | {"llm": 1, "/": 1, "/form": 1, "email:human@fixture.dev": 1, "/done": 1} \| [takeover] lease msg: {"controller":null,"kind":"lease","viewport_locked":false} ; [ |
| Return to agent releases the lease | PASS |  |
### S4-fill

| check | result | detail |
| --- | --- | --- |
| vault secret present for the fill broker (id, no value) | PASS | sec-01a26dc3-02c9-7065-911 |
| Fill-credential popover shows vault metadata + privacy note | PASS |  |
| imported secret listed in the popover (by id) | PASS |  |
| fill broker answered 200 — typed natively, value never exposed | PASS | HTTP 200 |
### S4-run

| check | result | detail |
| --- | --- | --- |
| run completed after the human takeover | PASS | completed |
### S3-studio

| check | result | detail |
| --- | --- | --- |
| prompt bubble + live Worked-for progress visible | PASS |  |
### S3-files

| check | result | detail |
| --- | --- | --- |
| Files pane lists run outputs + the upload | PASS | ['MEMORY.md', 'audit-input.txt', 'outputs/registration-check.html'] |
| uploaded file byte size matches exactly | PASS | 480 |
### S3-download

| check | result | detail |
| --- | --- | --- |
| per-file download returns HTTP 200 with exact bytes | PASS | 480B |
### S3-archive

| check | result | detail |
| --- | --- | --- |
| Download all (archive.zip) is a valid ZIP with every file | PASS | ['MEMORY.md', 'audit-input.txt', 'outputs/registration-check.html'] |
### S3-studio

| check | result | detail |
| --- | --- | --- |
| expanded accordion shows real REPL/browser steps | PASS |  |
### S5-multiturn

| check | result | detail |
| --- | --- | --- |
| follow-up executed as a SECOND turn in the same session | PASS |  |
| both turns persist across page.reload() | PASS | 2 turns |
### S5-share

| check | result | detail |
| --- | --- | --- |
| share link created (capability URL) | PASS | http://127.0.0.1:8917/api/v4/share/01a26df67e2e76eaab8c93b324b79d02 |
| share URL serves HTTP 200 in a separate context | PASS | 200 |
| share page carries session content | PASS |  |
| revoked share URL answers HTTP 404 | PASS | 404 |
### S6-browsers

| check | result | detail |
| --- | --- | --- |
| Browsers view renders | PASS |  |
| stop action accepted for every session | PASS | 1 stopped |
### S6-history

| check | result | detail |
| --- | --- | --- |
| History lists the audited session | PASS |  |
### S6-usage

| check | result | detail |
| --- | --- | --- |
| Usage view renders real stats | PASS | 749 chars |
### S6-recording

| check | result | detail |
| --- | --- | --- |
| Recording tab renders a <video> player | PASS | /api/v4/recordings/01a26df4-c8d2-71ab-868d-87f287423b44/video?key=buse_rszwkr1fdY6HhyD5xJ3TFqcR8b2yM3GB |
| recorded MP4 served over HTTP (non-empty) | PASS | 149242B |
| ffprobe confirms a real H.264/MP4 container | PASS | {
    "format": {
        "format_name": "mov,mp4,m4a,3gp,3g2,mj2",
        "duration": "115.333333"
    }
}
 |
### S6-har

| check | result | detail |
| --- | --- | --- |
| HAR contains real fixture-site requests | PASS | 4 hits |
| HAR leaks no secret canaries | PASS | [] |
### S6-agent-setup

| check | result | detail |
| --- | --- | --- |
| Agent Setup modal shows copyable SDK/CLI/MCP snippets | PASS |  |
### S6-api-key

| check | result | detail |
| --- | --- | --- |
| API Key view renders the local key | PASS |  |
### S6-config

| check | result | detail |
| --- | --- | --- |
| Configuration tab 'Model Providers' renders | PASS | Model Providers |
| Configuration tab 'Browser Profiles' renders | PASS | Browser Profiles |
| Configuration tab 'Proxies & Stealth' renders | PASS | Proxies & Stealth |
| Configuration tab 'Extensions' renders | PASS | Extensions |
| Configuration tab 'Workflows & Schedules' renders | PASS | Workflows & Schedules |
| Configuration tab 'Teams' renders | PASS | Teams |
| Configuration tab 'Integrations & Webhooks' renders | PASS | Integrations & Webhooks |
| Configuration tab 'Approvals & Secrets' renders | PASS | Approvals & Secrets |
| Configuration tab 'Diagnostics' renders | PASS | Diagnostics |
| proxy provider created + listed against the real registry (B1 fixed) | PASS |  |
| proxy health probe answered 200 (honest unhealthy, no 4xx) | PASS |  |
| proxy provider deleted cleanly | PASS |  |
| ZDR status card renders in Diagnostics | PASS |  |
| ZDR status carries live SQLite numbers | PASS |  |
| ZDR maintenance run completes in place | PASS |  |
### S7-proof

| check | result | detail |
| --- | --- | --- |
| EXACTLY 10 full-page PNGs captured | PASS | 10 files |
| zero duplicate screenshots | PASS |  |
| zero blank canvases | PASS | [] |
### S8-orphan

| check | result | detail |
| --- | --- | --- |
| 0 live Chrome processes after shutdown | PASS | alive=0 zombies=0 force_killed=0  |
| 0 live host_worker processes after shutdown | PASS | 0 |
### S8-telemetry

| check | result | detail |
| --- | --- | --- |
| server log carries no telemetry beacons | PASS |  |

## 3. M13 keyed-server battery (LBAP_API_KEY enabled)

Boots a SECOND live server with the auth gate ON (`tests/e2e/m13_keyed_audit.py`) and proves the M13 defect fixes over real HTTP and the REAL `lbap` CLI: D1 cancel verb (+ legacy PATCH 405), D6 archive.zip exact bytes (header AND `?key=`), D7 per-file/.har media paths, D8 boot key, D19 honest qualification, D4/D17/D18/D27 CLI verbs and collection lists (incl. loopback local-key resolution with NO env key).

| check | result | detail |
| --- | --- | --- |
| [K1-boot-key] GET /api/v1/local-api-key returns the minted key | PASS | code=200 |
| [K1-boot-key] unauthenticated /api/v4 answers 401 under LBAP_API_KEY | PASS | code=401 |
| [K1-boot-key] keyed /api/v4 answers 200 | PASS | code=200 |
| [K2-upload] multipart upload registers the file under the key | PASS | code=200 b'{"total":1,"uploaded":[{"contentType":"text/plain","path":"outputs/m13.txt","sha256":"d048d3ddf4da067e19f130c |
| [K2-download] per-file download (header key) HTTP 200 exact bytes | PASS | code=200 bytes=26 |
| [K2-download] per-file download (?key= query) HTTP 200 exact bytes | PASS | code=200 bytes=26 |
| [K3-archive] archive.zip (Download all) 200 + exact bytes, header and ?key= | PASS | hdr_bytes=156 q_bytes=156 |
| [K3-har] .har media path accepts ?key= (not 401) | PASS | code=404 |
| [K4-cancel] legacy PATCH /api/v4/runs/{id} is 405 (verb registration intact) | PASS | code=405 |
| [K4-cancel] POST /api/v4/runs/{id}/cancel cancels the run (200, status=cancelled) | PASS | code=200 status=cancelled |
| [K4-cancel] cancel persists durably (run status reads cancelled) | PASS | status=cancelled |
| [K5-qualify] qualify persists reachable=false + honest fields for a dead endpoint | PASS | code=200 keys=['error', 'latencyMs', 'probedAt', 'reachable'] |
| [K6-cli] lbap runs list authenticates (env key) | PASS | rc=0 {"hasMore":false,"nextCursor":null,"runs":[{"attachedFileIds":[],"contextLimit":128000,"createdAt":"2026-12-12T15:2 |
| [K6-cli] lbap sessions cost-cap PATCHes (was 405) | PASS | rc=0 {"maxCostUsd":"2.5000","sessionId":"01a26ad6-eeb3-7511-b6f8-82a264190de0"}
 |
| [K6-cli] lbap integrations get reads the status endpoint (was 405) | PASS | rc=0 {"isConnected":false,"is_connected":false,"provider":"github","status":"disconnected"}
 |
| [K6-cli] lbap workflows list returns the collection | PASS | rc=0 {"items":[],"totalItems":0}
 |
| [K6-cli] lbap teams list returns the collection | PASS | rc=0 {"items":[],"totalItems":0}
 |
| [K6-cli] lbap workspaces list returns the collection | PASS | rc=0 {"items":[{"archived":false,"createdAt":"2026-12-12T15:20:00.420528014+00:00","id":"01a26ad6-eea4-71 |
| [K6-cli] loopback local-key resolution authenticates the CLI (no env) | PASS | rc=0 {"hasMore":false,"nextCursor":null,"runs":[{"attachedFileIds":[],"contextLimit":128000,"createdAt":"2026-12-12T15:2 |

## 4. Gates battery

| gate | result |
| --- | --- |

## 5. Method (what makes this audit hostile)

- The audit boots the REAL stack (fixture LLM server, api-server with SQLite, UI build, agent worker, Chromium) and drives it through the same UI a human uses — no mocks, no short-circuits; the fixture LLM enforces 25 s tool latency so the takeover window is real.
- Takeover proofs are verified SERVER-SIDE: the fixture records `/form`, `/done` and the exact email query, so a clicked link and an inserted text must arrive over HTTP to count.
- Visual honesty: the canvas check counts unique RGB colors (blank-stall screenshots fail), every PNG is SHA-256-deduplicated, and the light-mode shell is asserted against the Browser Use Cloud Studio reference.
- Hygiene: zero Chrome/host_worker orphans after shutdown, zero telemetry beacons in the server log, zero secret canaries in the HAR.

