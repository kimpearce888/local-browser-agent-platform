# ADR-048: DEBT-02 lbap-netd — the Loopback Egress Helper Daemon for Rootless-Container Mode (PSD §3.4), with a Real-Handshake Probe

- **Status:** Accepted (2026-12-08)
- **Task:** DEBT-02 (TODO "Post-v1.0 Recorded Deferrals"; deferred from M4-05). PSD §3.4 line 115: "On Ubuntu 24.04 with `apparmor_restrict_unprivileged_userns=1`, detect honestly and use rootless container / `lbap-netd` helper when available — never silently downgrade to Trusted Host."
- **Extends:** ADR-021-era `sandbox.rs` (the honest detection: `UsernsStatus`, `Helpers`, `chromium_launch_decision`), `egress.rs` (`AddrClass` classifier — the §3.4 blocklist), `HostDenyList::telemetry_default`.

## Context

The detection seam has been honest from the start: on a userns-restricted
host with no helper, `chromium_launch_decision` REFUSES instead of
silently downgrading. But one of the three helpers it accepts —
`lbap-netd` — did not exist: `Helpers::probe` merely checked whether a
socket file named by `LBAP_NETD_SOCKET` exists. A stale socket file
would count as a working helper; and the "helper" it promised (an
egress policy enforcer for containerized sessions) was never built.

## Decision

### 1. What lbap-netd IS (and honestly is NOT)

A small, auditable loopback-only UNIX-socket daemon
(`crates/policy-security/src/bin/lbap-netd.rs`, protocol module
`netd.rs`): a **split-plane L4 egress relay** for sessions running in a
rootless container (own netns → cannot reach host loopback where the
local LLM servers live). Sessions connect to netd through the shared
UNIX socket; netd relays TCP only to operator-allow-listed
`host:port` pairs — the configured LLM inference routes — and enforces
the full §3.4 blocklist on everything else.

**Honest scope boundary (L4):** a TCP relay cannot distinguish HTTP
paths, so "blocking admin routes like LM Studio model download/unload
from untrusted Python" is enforced at the layers that CAN see paths:
the REPL plan's `ForbiddenSet` (already shipped) and the HTTP-layer
egress policy. netd's L4 guarantee is: the container reaches ONLY the
hosts:ports the operator allow-listed — a wrong host is impossible,
not just a wrong path.

### 2. Protocol (`lbap.netd.v1`, newline-delimited JSON control frames)

1. C→S `{"v":1,"op":"auth","token":...,"session":...}` — constant-time
   token compare against `LBAP_NETD_TOKEN`; failure = one
   `auth_failed` frame, socket closed.
2. S→C `{"ok":true,"netd":"lbap.netd.v1"}` — handshake proof.
3. C→S `{"op":"connect","host":...,"port":...}`:
   - host on the telemetry deny-list (default) → `deny_host:telemetry`;
   - host NOT in the allow-list → `not_allowlisted`;
   - resolved IP hits a blocked class (loopback, RFC1918, CGNAT,
     link-local, multicast, unspecified, v4-mapped-v6, cloud metadata)
     and is not explicitly whitelisted → `deny_class:<class>`;
   - allow-list entry may pin an IP (`host|ip`) to defeat DNS
     rebinding: the CONNECT must resolve to THAT IP or is refused
     `deny_class:rebind`;
   - per-connection cap exhausted → `limit`.
4. S→C `{"ok":true,"ip":"<resolved>"}` then the SAME socket becomes a
   raw bidirectional relay to the target — zero-copy `io::copy` in
   both directions until either side closes.
5. DNS is resolved immediately before `connect()` (§3.4), on the
   server side, where the operator's resolver lives.

### 3. The probe becomes a REAL handshake

`Helpers::probe`'s netd leg now DIALS the socket, authenticates, and
counts only a live `{"ok":true,"netd":...}` answer (1.5 s timeout) —
the same standard the `unshare` leg set with its real
`unshare -Ur true` exec. No token configured → `netd: false` (an
unverifiable helper must not count). `chromium_launch_decision`
therefore only honors a netd that is actually answering, and a
container-mode client (`netd::Client`) is what the worker uses to
route inference egress through the helper.

### 4. Tests (all REAL, no mocks)

- e2e over a REAL temp unix socket: real upstream TCP echo server —
  auth round-trip; loopback CONNECT refused by class; telemetry host
  refused by default deny-list; unlisted host refused; allow-listed
  host pinned to its IP relays bytes bidirectionally; rebind
  (allow-list pin mismatch) refused; wrong token refused and socket
  closed; per-conn cap enforced.
- probe: live netd → `Helpers { netd: true }`; dead socket file →
  `netd: false`; `chromium_launch_decision` on a restricted-userns
  host with ONLY a live netd → `Args` (not `Refused`).

## Consequences

- The §3.4 sentence is now true end to end: detection is honest, the
  named helper exists, and "when available" is verified by a live
  handshake rather than a file stat.
- DEBT-02 closes; DEBT-03 (cluster dispatch) and DEBT-04 (password
  reset / rate limiting) remain the recorded backlog.
