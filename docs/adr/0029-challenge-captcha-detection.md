# ADR-029: Challenge/CAPTCHA Detection — Widget vs Bot Wall, Human Handoff, Optional Solver (M2-08)

**Status:** Accepted · **Date:** 2026-12-06 · **Milestone:** M2-08
**Complements:** ADR-021 (page-level CDP sockets), ADR-026/027 (browser lifecycle + live viewer), ADR-028 (capability URLs)

## Context

The TODO's M2-07 bullet had two halves; the share half shipped as
ADR-028. The remaining half: "Challenge/CAPTCHA Detection (distinguishing
CAPTCHA widget vs bot wall, routing to human handoff or optional external
solver adapter)". The vendored Cloud V4 document declares NO challenge
surface (zero paths, zero schemas) — like the live viewer (ADR-027) and
the capability URLs (ADR-028), this is a local-only extension, which is
exactly the pattern those ADRs established. The v4 facade already passes
`solveCaptchas` through to browser metadata; nothing consumed it.

## Decision

### 1. One detection script, Rust owns the verdict

`browser_runtime::cdp::challenge` walks EVERY page target of the live
tree (`discover_page_ws_urls` over `/json/list` — the plural sibling of
the M1 attach discovery), connects a page-level socket per page (ADR-021:
CfT 140+ refuses page-domain routing on the browser-wide socket) and
evaluates one defensive DOM-signature script. The JS returns only
**signals** (plus url/title); the Rust `classify()` owns the verdict:

- `bot_wall` — interstitial-class signals: CF `challenge-platform`
  script/`#challenge-form`, wall titles ("Just a moment…", "Access
  denied"…), PerimeterX block. **Wall beats widget**: a Cloudflare
  interstitial wraps a Turnstile widget, but the visitor is still blocked.
- `widget` — in-page interactive challenges: reCAPTCHA (`[data-sitekey]`,
  `.g-recaptcha`), hCaptcha, Turnstile, Arkose/FunCaptcha. Solvable in place.
- `none` — no known signals; unknown DOM is honestly "none", never guessed.

Session verdict = the WORST page (`bot_wall > widget > none`) — a
challenge anywhere in the tree blocks the session. A page whose socket or
evaluate fails is skipped (partial truth beats no truth); a totally
unreachable tree is an error.

### 2. Durable reports; handoff and solver routing are flags on the row

Migration 7 adds `challenge_reports` (one row per detection, latest per
session = current state): `kind`, `signals_json`, `page_url`,
`page_title`, `handoff_requested`, `solver_dispatched`, `detected_at`,
`resolved_at`. Routing is explicit and durable:

- `POST /api/v1/sessions/{id}/challenge/detect` — run + persist
  (404 unknown session, **409 when there is no live tree**: detection is
  a real capability, never a guess).
- `GET  …/challenge` — latest report or honest null.
- `POST …/challenge/handoff` — flag `handoffRequested=true` on the latest
  report (survives restarts; operators poll the surface).
- `DELETE …/challenge` — the human handled it: stamp `resolved_at`;
  flags survive resolve (history, not erasure).
- `POST …/challenge/solve` — dispatch the report to
  `LBAP_CAPTCHA_SOLVER_URL` (reqwest blocking in `spawn_blocking`, 10s
  budget). **No adapter = honest 409; adapter failure = honest 502 with
  the reason; a failed dispatch never sets `solver_dispatched`.** The
  facade never fakes a solve — the same honesty rule as ADR-025's prices.

### 3. ZDR cascade extends to challenge data

`cascade_delete_session` removes the session's reports with everything
else: a purged session leaves no challenge history.

## Consequences

- The DevTools port is NOT exposed in any API view (no `cdpPort` in the
  browser surface) — tests read `DevToolsActivePort` from the profile
  working dir, the same file `ChromiumSupervisor` reads.
- `LiveBrowser` now carries `cdp_port` so handlers can walk pages without
  re-parsing the WS URL.
- The API-server gained `reqwest` as a real dependency (was dev-only) and
  the workspace reqwest gained the `json` feature.
- The SDK gate is untouched (49 PASS / 2 EXPECTED-FAIL): the vendored
  surface has no challenge ops, so no gate legs exist to flip.
- Tests are real-chromium end-to-end: g-recaptcha page → `widget`,
  CF-wall page → `bot_wall`, blank → `none`, handoff/solve/502 flows,
  plus storage unit tests and a pure classifier table test.

## References

- `crates/browser-runtime/src/cdp/challenge.rs` (script, classifier, `detect_live`),
  `crates/browser-runtime/src/chromium.rs` (`discover_page_ws_urls`)
- `crates/storage/src/challenge.rs` + migration 7
- `crates/api-server/src/challenge.rs` (routes) + `v4.rs` cascade + config
- `crates/api-server/tests/v4_compat.rs` (`challenge_*`, 4 tests)
