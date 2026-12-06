# ADR-027: Browser Session Timeout Reaper + Per-Session Live Viewer (M2-06)

**Status:** Accepted · **Date:** 2026-12-06 · **Milestone:** M2-06
**Complements:** ADR-026 (real browser lifecycle), ADR-021 (viewer attach), ADR-022 (durable layer)

## Context

ADR-026 declared a local session timeout (`BROWSER_SESSION_TIMEOUT_SECS`,
3600s) and reported `timeoutAt` as a real deadline — but nothing enforced
it: a forgotten browser tree lived forever. `liveUrl` was honestly null
because the M1-11 viewer attach machinery (screencast multiplexer, frame
pump, input dispatch) existed but was wired only inside the M1-11 gate
test. HANDOVER M2-06 asks for both: enforcement and a real live viewer.

## Decision

### 1. The timeout is configuration, the reaper is a loop

`ControlPlaneConfig.browser_session_timeout_secs` (env
`LBAP_BROWSER_SESSION_TIMEOUT_SECS`, default 3600) is the single source:
`timeoutAt` in every view is `startedAt + this`, and the reaper uses the
same value. The server bootstrap spawns a background loop (15s tick,
inside the serve runtime — `Handle::try_current` guards non-runtime test
contexts) calling `reap_expired_browsers`. Tests drive the same function
directly, so enforcement is testable without waiting an hour.

### 2. Reaping is the same durable stop as a user's stop

`stop_live_tree` is the shared primitive (extracted from the M2-05 PATCH
handler): registry removal → graceful screencast detach → whole
process-group reap (SIGTERM → SIGKILL) → profile lease release → flat
exit-status note. The reaper adds `browserTimedOut=true` to the note and
transitions the session to the terminal state. An expired tree therefore
looks exactly like a stopped one, plus the honest reason. Idempotent: a
second pass reaps nothing.

### 3. liveUrl is a real per-session page, not a claim

On a successful launch, `create` attaches the session's own live viewer:
page-level CDP socket (the CfT 140+ lesson from ADR-021), a
`ScreencastMultiplexer` per session pumping frames into a per-session
`ViewerState`. Two new routes on the control-plane router:

- `GET /api/v1/viewer/{session}/live` — self-contained HTML page (no
  external assets, responsive) that draws the base64 JPEG frames on a
  canvas and reconnects honestly after a disconnect.
- `GET /api/v1/viewer/{session}/stream` — the WebSocket that page
  consumes; reuses the M1-11 `run_viewer` loop (lease snapshot + frames).

`liveUrl` reports the page URL (`http://{Host}/api/v1/viewer/{id}/live`).
Attach failure (page socket not ready, screencast error) keeps the
browser running and records `browserLiveViewer=false` +
`browserViewerError` — liveUrl stays null rather than pointing at
something that serves nothing. Stopped/unknown sessions get a real 404.

The M1-11 detached trunk route (`/api/v1/viewer/{session}`) is untouched;
the new paths are distinct so both coexist.

### 4. Metadata stays a flat string map

The SDK contract from ADR-026 holds: `browserLiveViewer`,
`browserViewerError`, `browserTimedOut`, `browserStopExitCode` are all
flat string keys.

## Consequences

- `browsers.list` still reports `liveUrl: null` (per-session lookup);
  `browsers.get` returns the live URL while the tree lives.
- The reaper only reaps trees in the live registry — never-launched
  sessions (honest no-launch mode) age out as rows, unchanged.
- A 15s reaper tick means up to 15s of overshoot past `timeoutAt`; the
  reported deadline remains exact.

## References

- `crates/api-server/src/v4b.rs` (`stop_live_tree`, `reap_expired_browsers`,
  `viewer_live_page`, `viewer_session_ws`, `viewer_page_html`)
- `crates/api-server/src/lib.rs` (bootstrap spawn), `crates/api-server/src/queries.rs`
  (routes + config field)
- `crates/api-server/tests/v4_compat.rs` (`live_url_serves_the_real_screencast_for_the_session`,
  `timeout_reaper_reaps_expired_trees_and_marks_them_durably`,
  `reaper_leaves_young_trees_and_plain_sessions_alone`)
