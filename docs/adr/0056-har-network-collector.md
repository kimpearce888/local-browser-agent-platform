# ADR-056: M6-05 — HAR 1.2 Network Collector

- **Status:** Accepted (2026-12-08)
- **Task:** M6-05 — PSD §3.3 fan-out #3: "HAR 1.2 Network Collector
  (redacts `Authorization`, `Cookie`, `Set-Cookie`,
  `Proxy-Authorization`, and secret canary values before
  persistence)". Pays the ADR-0036 §7 recorded deferral ("No HAR
  writer ... exists yet; when those surfaces land they MUST route
  through `storage::redaction::scrub`") and the M3-03 TODO note
  ("M3-08 gate MUST route them through storage::redaction::scrub").

## Context

The CDP multiplexer already broadcasts every browser event
(`subscribe_events`), and the Network domain events
(`Network.requestWillBeSent` / `responseReceived` /
`loadingFailed`) flow through that broadcast today — the M4 checkout
interceptor consumes them. Nothing turned them into a HAR 1.2
artifact; network forensics for a session existed only as raw
run-events, if at all.

## Decision

`browser-runtime::har` (new module):

1. **`HarCollector`** consumes CDP events and maintains entries
   keyed by `requestId`:
   - `Network.requestWillBeSent` opens an entry (wall clock for
     `startedDateTime`, monotonically-diffed CDP timestamps for
     `timings.wait`);
   - `Network.responseReceived` closes it (status/statusText/
     headers/mimeType);
   - `Network.loadingFailed` closes it with `status: 0` and the
     error text; an UNMATCHED failure event becomes a standalone
     failed entry (unknown request fields honest-empty) — failures
     are forensics and are never silently dropped.
2. **Redaction happens BEFORE any serialization/persistence** (the
   PSD's exact ordering). The header name list covers BOTH
   directions case-insensitively: `authorization`, `cookie`,
   `set-cookie`, `proxy-authorization` — the value becomes
   `[REDACTED]` while the header NAME survives (diagnostics keep
   the fact a credential header was sent; the credential does not).
   The structured HAR `cookies` arrays export as `[]` (names could
   themselves be identifying). Every surviving header value, the
   URL and each query-string value go through
   `storage::redaction::scrub` — the canary values planted in the
   vault are scrubbed with the SAME engine as run-events, so a
   leaked secret is `[REDACTED:lbap-canary]` everywhere. With no
   canary set installed, scrub is an honest no-op (documented, not
   an error).
3. **`to_har_value()`** emits a valid HAR 1.2 envelope
   (`log.version == "1.2"`, `creator`, entries with required
   request/response/cache/timings fields; `headersSize`/`bodySize`
   stay `-1` = "unknown" rather than invented numbers).
4. **`write_to(path)`** persists atomically (tmp file + rename),
   so a reader never observes a half-written HAR.

Scope note (honest): this lands the collector + wire format +
redaction contract and proves them over the REAL gateway broadcast
(mock browser socket, `MockAction::Emit` Network events). Automatic
start/stop of a collector per session at the supervisor layer
(choosing which sessions record, artifact-ledger registration) is
deliberately NOT in this atomic task; the collector is ready to be
owned by whatever session lifecycle lands it.

## Consequences

- PSD §3.3 fan-out #3 exists and cannot leak the four credential
  headers or planted canaries into a persisted HAR.
- ADR-0036 §7 / M3-03 deferral is paid with the mandated engine
  (`storage::redaction::scrub`), not a parallel redactor.
- The collector subscribes to the EXISTING broadcast — no new CDP
  wire commands, no `Network.enable` changes.
