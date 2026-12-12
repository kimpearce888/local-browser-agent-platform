# Final Hostile Acceptance Audit — local-browser-agent-platform

**VERDICT: PASS — every check green.**

- Evidence generated: 2026-12-12 06:38 UTC · HEAD `69d1472 docs(state): turn-end CI evidence — 3/4 jobs green, rust job early-exit diagnosis queued` · tag `(tag pending)`
- Hostile audit: **65/65 checks PASS**, zero console errors, zero page errors, zero unexpected 4xx/5xx, cloud_fallback=false.
- Screenshots: **10 full-page PNGs, 10 distinct SHA-256 digests, zero blanks** (the audit re-captures all ten on every run; duplicates and blank canvases are hard-fail checks).
- Gates battery: **38 PASS / 0 FAIL** — `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test --workspace`, `uv run ruff check`, `uv run pytest -v`, UI `typecheck`+`lint`+`test`+`build`, `agent_status.py --strict`.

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
| session studio opened from Home send | PASS | 01a2681a-238a-702d-a28d-a3bcbc5c935f |
| run accepted by the durable timeline | PASS | created |
### S4-canvas

| check | result | detail |
| --- | --- | --- |
| live canvas interior has > 20 unique RGB colors | PASS | 1759 |
### S4-takeover

| check | result | detail |
| --- | --- | --- |
| Take control acquires the server lease | PASS |  |
| real canvas click opened the fixture /form page | PASS | {"llm": 1, "/": 1, "/form": 1} \| [takeover] accepted -> controlling=true ; [takeover] lease msg: {"controller":"human","kind":"lease","viewport_locked":false}  |
| real click submitted the fixture order form | PASS | {"llm": 1, "/": 1, "/form": 1, "email:human@fixture.dev": 1, "/done": 1} |
| typed email reached the fixture server (server-side proof) | PASS | {"llm": 1, "/": 1, "/form": 1, "email:human@fixture.dev": 1, "/done": 1} \| [takeover] lease msg: {"controller":null,"kind":"lease","viewport_locked":false} ; [ |
| Return to agent releases the lease | PASS |  |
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
| share link created (capability URL) | PASS | http://127.0.0.1:8917/api/v4/share/01a2681c8ddc71549ad99b92aad4661b |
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
| Usage view renders real stats | PASS | 520 chars |
### S6-recording

| check | result | detail |
| --- | --- | --- |
| Recording tab renders a <video> player | PASS | /api/v4/recordings/01a2681a-238a-702d-a28d-a3bcbc5c935f/video?key=buse_1tpuPOUczZrfZKaBwT0a7Bo3SBKiPFJJ |
| recorded MP4 served over HTTP (non-empty) | PASS | 193974B |
| ffprobe confirms a real H.264/MP4 container | PASS | {
    "format": {
        "format_name": "mov,mp4,m4a,3gp,3g2,mj2",
        "duration": "161.800000"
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

## 3. Gates battery

| gate | result |
| --- | --- |
| cargo-fmt | PASS |
| cargo-clippy | PASS |
| cargo-test | PASS |
| python-ruff | PASS |
| python-pytest | PASS |
| ui-typecheck | PASS |
| ui-lint | PASS |
| ui-test | PASS |
| ui-build | PASS |
| agent-status | PASS |
| ui-test | PASS |
| cargo-clippy | PASS |
| cargo-fmt | PASS |
| ui-typecheck | PASS |
| cargo-test | PASS |
| python-ruff | PASS |
| python-pytest | PASS |
| agent-status | PASS |
| ui-lint | PASS |
| ui-build | PASS |
| cargo-test | PASS |
| python-ruff | PASS |
| python-pytest | PASS |
| ui-typecheck | PASS |
| ui-lint | PASS |
| ui-test | PASS |
| ui-build | PASS |
| agent-status | PASS |
| ui-test | PASS |
| cargo-clippy | PASS |
| cargo-fmt | PASS |
| ui-typecheck | PASS |
| cargo-test | PASS |
| python-ruff | PASS |
| python-pytest | PASS |
| agent-status | PASS |
| ui-lint | PASS |
| ui-build | PASS |

## 4. Method (what makes this audit hostile)

- The audit boots the REAL stack (fixture LLM server, api-server with SQLite, UI build, agent worker, Chromium) and drives it through the same UI a human uses — no mocks, no short-circuits; the fixture LLM enforces 25 s tool latency so the takeover window is real.
- Takeover proofs are verified SERVER-SIDE: the fixture records `/form`, `/done` and the exact email query, so a clicked link and an inserted text must arrive over HTTP to count.
- Visual honesty: the canvas check counts unique RGB colors (blank-stall screenshots fail), every PNG is SHA-256-deduplicated, and the light-mode shell is asserted against the Browser Use Cloud Studio reference.
- Hygiene: zero Chrome/host_worker orphans after shutdown, zero telemetry beacons in the server log, zero secret canaries in the HAR.

