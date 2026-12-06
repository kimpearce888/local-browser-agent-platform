# ADR-026: Real Browser Session Lifecycle (M2-05)

**Status:** Accepted · **Date:** 2026-12-05 · **Milestone:** M2-05
**Complements:** ADR-022 (durable layer), ADR-025 (usage contract), ADR-021 (viewer attach)

## Context

`/api/v4/browsers` created session rows but never touched a real
chromium: `cdpUrl`/`liveUrl` were permanently null and `stop` was only a
durable state flip. The HANDOVER requires browsers.create/start to run
the actual chromium runtime with real `cdpUrl`, honest absence otherwise,
and durable stop semantics. Meanwhile the pieces existed but were only
wired inside tests: `ChromiumSupervisor` (M1-09), profile leases,
DevToolsActivePort discovery, and the M1-11 viewer attach machinery.

## Decision

### 1. The facade owns a real browser runtime

`ControlPlaneState.browser_rt: BrowserRuntimeState` carries the shared
`ChromiumSupervisor`, the resolved chromium executable, and the registry
of live browser trees. The executable resolves in order: explicit
`config.chromium_path` → pinned CfT layout under `browsers_cache_root` →
any `chromium-*` version directory there (playwright-compatible layout),
highest version wins. No executable means honest no-launch mode: sessions
are still created with `cdpUrl: null` — never a fake URL.

### 2. create launches a real process tree

`POST /api/v4/browsers` with an available executable: a fresh profile
lease is acquired for the new session id, chromium is launched via
`spawn_blocking` (`--no-sandbox` per the M1-11 root-user lesson, no
`--disable-gpu` — software GL paints), and the response carries the REAL
browser-wide DevTools WS URL (`ws://127.0.0.1:{port}{ws_path}`) read from
DevToolsActivePort. `timeoutAt` becomes a real deadline
(`startedAt + BROWSER_SESSION_TIMEOUT_SECS`, local declared 3600s). A
failed launch records the reason durably (`browserLaunchFailed=true`,
`browserLaunchReason`), transitions the session to the terminal state and
returns HTTP 502 — never a session that pretends to be alive.

### 3. Metadata is a flat string map

The vendored SDK types session `metadata` as `dict[str, str]`. All
browser facts therefore live in flat string keys: `browserLaunched`,
`browserPid`, `browserProfileId`, `browserHeadless`, `browserCdpPort`,
`browserStoppedCleanly`, `browserStopExitCode`, `browserStopError`,
`browserReconciled`, `browserReconcileReason`. A nested object there
fails SDK validation (observed live in the gate).

### 4. Stop is a real, idempotent, durable reap

`PATCH /api/v4/browsers/{id} action=stop`: the live tree is removed from
the registry, reaped WHOLE (process-group SIGTERM → SIGKILL escalation),
its profile lease released, and the durable session records the exit
status before the terminal transition. Already-terminal sessions return
their durable view instead of a 409 on the illegal no-op transition.
The `Drop` best-effort kill in `BrowserHandle` remains the orphan
backstop.

### 5. Boot reconciliation

Browser sessions marked `browserLaunched=true` that are non-terminal at
server boot are transitioned to the terminal state with
`browserReconciled=true` — their process tree died with the previous
server, and `active` after a restart would be a lie. Sessions without the
launch marker (agent session queues, ADR-022) are untouched.

### 6. liveUrl stays honestly null

The M1-11 viewer gateway attach (screencast multiplexer per session) is
per-session machinery not wired into the facade here; `liveUrl` remains
null until that wiring lands (M2-06 scope), rather than emitting a URL
that serves nothing.

## Consequences

- `browsers.list` reports `cdpUrl: null` (live URLs are a per-session
  lookup); `browsers.get` returns the live URL while the tree lives.
- Timeout enforcement (a reaper task killing trees past `timeoutAt`) is
  declared but not yet implemented — M2-06.
- `browserCostUsd` stays honestly `"0.0000"`: LBAP hosts the browser
  locally; there is no external hosting price to report (ADR-025 rule).

## References

- `crates/api-server/src/v4b.rs` (`BrowserRuntimeState`, `create_browser_session`,
  `update_browser_session`, `reconcile_orphaned_browsers`, `resolve_chromium`)
- `crates/api-server/tests/v4_compat.rs`
  (`browser_sessions_launch_real_chromium_and_stop_durably`,
  `boot_reconciliation_marks_orphaned_browser_sessions_stopped`,
  `browser_sessions_without_chromium_report_honest_nulls`)
- `crates/browser-runtime/src/supervisor.rs`, `crates/core-domain/src/leases.rs`
