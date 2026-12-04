# ADR-014: Authenticated CDP Gateway + Single Screencast Multiplexer (M1-04)

- **Date:** 2026-12-04
- **Status:** Accepted
- **Milestone / Task:** M1-04
- **Decider:** Autonomous Agent

## Context

PSD §3.3 demands a **single CDP Multiplexer** that exclusively owns
`Page.startScreencast` (bounded in-flight acks) and fans frames to the Live
Viewer, the wall-clock-paced MP4 recorder, the HAR collector, and optional
observer leases. The TODO sharpens the gateway requirements: authenticated,
loopback default, scoped capability tokens, token redaction. Two protocol
facts shaped the design (both verified against the real protocol shape):

1. The browser-wide DevTools socket (`DevToolsActivePort` WS path from
   M1-03) requires an explicit `Target.attachToTarget(flatten=true)`
   handshake before any `Page.*` command — commands must carry the returned
   `sessionId`.
2. tokio-tungstenite 0.30.0 (ADR-010 baseline) provides the async client;
   tokio broadcast/oneshot/mpsc provide the fan-out and correlation
   primitives. Versions verified live on crates.io 2026-12-04
   (futures-util 0.3.34, getrandom 0.4.3 for token entropy).

## Options Considered

1. **Option A: per-consumer CDP connections.** Every consumer opens its own
   WebSocket to Chrome. (Cons: Chromium would run multiple screencast
   streams or fight over single-stream resources; lease checks and
   redaction would be unenforceable; violates PSD's "single multiplexer".)
2. **Option B: gateway as plain proxy** (forward everything). (Cons: no
   scoping — a leaked viewer token could `Runtime.evaluate`; no redaction
   seam; multiplexer ownership undefined.)
3. **Option C (chosen): one authenticated in-process gateway** — a single
   WS client to the browser socket with request correlation, lazy
   page-session attach, a deny-by-default `Scope` policy, opaque capability
   tokens bound to scopes, and token redaction; the multiplexer is a
   `System`-scope component built on top of it.
4. **Option D: capability tokens with JWT-style structure.** Rejected: the
   tokens never leave process boundaries until the M4 API server exists; an
   opaque 128-bit OS-random secret in an in-process registry is simpler and
   cannot be forged or tampered with offline.

## Decision

- **Gateway** (`cdp/gateway.rs`): `CdpGateway::connect(url)` validates
  loopback-only `ws://` URLs BEFORE any I/O (refuses RFC1918/metadata hosts
  — the split-plane posture of PSD §3.4), then spawns reader/writer tasks
  over one socket. Requests are correlated by monotonic id (oneshot per
  command, 30 s timeout); `Page./Input./Emulation./Runtime./DOM./Network.`
  methods lazily trigger the `Target.getTargets` →
  `Target.attachToTarget(flatten=true)` handshake once and are routed with
  the cached `sessionId` (verified: second command reuses the session,
  exactly one handshake). Events broadcast to subscribers over a bounded
  channel (1024); lag surfaces as an explicit `RecvError::Lagged` count —
  dropped events are never silent. Connection drops fail all pending
  commands with a typed error and flip `is_closed()`.
- **Scopes** (`cdp/capability.rs`): `System` (platform components, never
  issued over the wire), `Agent` (everything EXCEPT the screencast trio),
  `Viewer` (allowlist = `Input.insertText` only — PSD's read-only viewer
  with clipboard/IME bridging). `MULTIPLEXER_OWNED_METHODS` enforces the
  single-stream ownership at the policy layer.
- **Tokens**: opaque 32-hex secrets (getrandom 0.4.3, OS RNG), bound to a
  scope in a registry, revocable; `Debug`/`Serialize` show only scope —
  the secret is reachable solely via `secret()` for the future transport
  layer. `redact()` scrubs any secret occurrence from strings that could
  ever be logged or persisted (unit-tested).
- **Multiplexer** (`cdp/multiplexer.rs`): one `Page.startScreencast` per
  browser. It subscribes to gateway events BEFORE sending
  `startScreencast` (no first-frame race), fans each `Page.screencastFrame`
  out to viewer (cap 64) and recorder (cap 128) broadcast channels, and
  acks Chromium immediately after fan-out enqueue — the bounded broadcast
  IS the backpressure boundary; a slow viewer observes `Lagged` while acks
  (and the Chromium encoder) keep flowing (proven by test: 4 frames into a
  capacity-2 channel → first recv is `Lagged(2)`, then the 2 retained
  frames, all 4 acks delivered). Double-activate is refused; deactivate is
  honest (`NotActive` on second stop).
- **Test seam**: `cdp/mock.rs` is a real in-process WebSocket CDP server
  with scripted actions (`Emit`, `ExpectMethod` + capture,
  `ExpectMethodError`, `Barrier` for deterministic fan-out/lag asserts),
  so every gateway/multiplexer behavior is tested over actual WS I/O with
  no Chromium and no network. Protocol violations the mock observes are
  recorded and asserted empty (`problems()`).

## Consequences & Verification

- Positive impacts: one screencast stream guaranteed; least-privilege
  surface per consumer; session routing correct for the browser-wide
  socket; honest failure modes everywhere (no swallowed errors, no silent
  drops); the M1-05+ supervisor/run integration and the Live Viewer
  endpoint can be built directly on `ScopedSender` + fan-out receivers.
- Trade-offs: whole-frame fan-out copies one `MultiplexedFrame` per
  subscriber (JPEG frames are small vs. JSON clones — acceptable);
  capability tokens are process-local until the M4 API server introduces
  transport; Windows has no `process_group` path yet (unchanged from
  ADR-013).
- Automated tests: 22 new tests (message classify/serialize/frame-decode/
  redaction; capability policies + token secrecy; gateway attach/routing/
  scope enforcement/token lifecycle/event broadcast/remote errors/drop
  handling/loopback refusal incl. metadata IP; multiplexer activate/fanout/
  immediate-ack/config capture/double-activate/deactivate/bounded-lag
  with continued acks/non-screencast-event noise survival). **Workspace
  total 114 tests exit 0** (browser-runtime 20 → 42), plus ruff/pytest 21,
  UI typecheck/lint/2 tests/build, `agent_status --strict` PASS.
