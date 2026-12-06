# ADR-034: Split-Plane Egress Gateway (M3-02)

**Status:** Accepted · **Date:** 2026-12-06 · **Milestone:** M3-02
**Scope:** `crates/policy-security` (new `gateway` module), `crates/browser-runtime` (`LaunchOptions.proxy_url`), `crates/api-server` (per-session proxy lifecycle), `sandbox.rs` (REPL proxy env)

## Context

PSD §3.4 requires a host-side per-session egress proxy enforcing network
policy across BOTH planes (Chromium and the Python REPL), resolving DNS
right before `connect()`, blocking loopback/RFC1918/CGNAT/link-local
(incl. cloud metadata)/multicast/unspecified/IPv4-mapped-IPv6 unless
explicitly whitelisted, denying PostHog and Browser Use feedback hosts by
default, and bridging ONLY narrow inference routes to configured local
LLM servers (admin routes like LM Studio model management or Ollama
`/api/pull` must be unreachable from untrusted Python).

M0 shipped the deterministic primitives (`egress.rs`: address
classification + telemetry deny list). M3-02 turns them into a real
enforcement engine.

## Decision

### 1. One engine, two delivery planes

`spawn_egress_proxy(SessionNetPolicy, Vec<LlmRoute>)` binds an ephemeral
loopback listener PER SESSION — isolation without auth headers: the
policy binds to the port, so cross-session pollution is structurally
impossible. Chromium reaches it via `--proxy-server` (+ `--proxy-bypass-
list=<-loopback>` so local inference stays direct); the Python REPL gets
`HTTP_PROXY`/`HTTPS_PROXY`/`LBAP_EGRESS_PROXY_URL` injected by the
audited M3-01 plan. `NO_PROXY` is deliberately NOT set: loopback
inference traffic from untrusted Python must cross the path gate.

### 2. Gate order (deny wins)

`gate_request`: (1) telemetry/feedback deny list FIRST; (2) inference
route match → path-prefix gate (plain HTTP only); (3) IP literals and
resolved addresses → `classify` + admin whitelist override; (4) domain
allowlist mode or public-allow default. Every denial carries an honest
machine-readable reason (`telemetry ... denied by default`, `not an
inference route`, class name + `blocked unless explicitly whitelisted`,
`not in the session allowlist`).

### 3. Rebinding defense = resolve-once, validate-all, connect-validated

`resolve_validated` performs exactly ONE resolution immediately before
connect (IP literals skip the lookup), and EVERY resolved address must
pass `gate_ip` — a resolver answer mixing a public and a private address
(all-or-nothing rule) is refused with a `rebinding defense` reason. The
proxy connects only to a validated address and never re-resolves. The
dual-family nuance is unit-tested: whitelisting only 127.0.0.1 while
localhost also answers ::1 is honestly denied.

### 4. The inference bridge is plain-HTTP by construction

TLS hides the request path, so CONNECT to an inference route is refused
(`plain-HTTP only`) — local LLM servers are plain HTTP on loopback
anyway, and the path gate (`/v1/chat/completions`, `/api/chat`, ...)
needs cleartext. `default_inference_routes` derives the narrow prefixes
from the configured URLs: LM Studio gets ONLY `/v1/*` (its `/api/*`
management surface is unreachable), Ollama gets chat/generate/embed/
tags/version but never `/api/pull`, `/api/delete`.

### 5. Lifecycle

`ControlPlaneConfig.egress_proxy_enabled` (env `LBAP_EGRESS_PROXY`,
default OFF until per-session policies surface in the API) spawns the
proxy BEFORE the Chromium launch (born with `--proxy-server` already
set; a spawn failure is an honest 502, never an unsandboxed fallback).
`stop_live_tree` and every launch-failure arm stop the proxy via
`drop_egress` — no listener outlives its session. The std-Mutex guard is
dropped before the `.await` (a guard across an await made the handler
future !Send — caught by the trait bound on the router).

### 6. Honest residual risk

Raw non-HTTP sockets from the Python plane do not cross this proxy;
full raw-socket enforcement requires the namespace helper
(`Helpers::netd`, PSD lbap-netd) and is asserted at the M3-08 acceptance
gate. This is documented in the module, not hidden.

## Evidence

- `policy-security` lib: 21 unit tests (gate order, admin whitelist
  override, allowlist suffix anchoring — `evilexample.com` is NOT
  `example.com`, inference path gating, loopback URL parsing, rebinding
  defense incl. dual-family refusal).
- `tests/gateway_e2e.rs`: 4 tests over REAL sockets — a tokio origin
  server on loopback (admin-whitelisted): CONNECT tunnel carries an
  inner GET; absolute-form request streams through; telemetry host and
  metadata IP and admin LLM path each get an honest 403 with the reason
  in the body; a hit counter proves denied requests NEVER reached the
  origin; CONNECT to the inference route is refused; allowlist mode
  blocks unlisted domains.
- `browser-runtime`: `chromium_command_args` extracted and unit-tested
  (`--proxy-server` + `--proxy-bypass-list=<-loopback>` pairing).
- `sandbox.rs` e2e: proxy env injection + non-loopback proxy refusal
  (pointing the untrusted plane at a third-party proxy would be an
  exfiltration channel).

## Alternatives considered

- RED/SOCKS-style transparent interception with iptables: needs
  NET_ADMIN, unavailable in target deployments; revisited with lbap-netd.
- TLS MITM for path-gating HTTPS to LLM routes: requires installing a CA
  into Chromium AND the REPL runtime — heavier and fragile; local
  servers are plain HTTP so HTTP-only gating is sufficient and honest.

## References

- `crates/policy-security/src/gateway.rs`, `crates/policy-security/src/egress.rs`
- `crates/policy-security/tests/gateway_e2e.rs`
- `crates/browser-runtime/src/supervisor.rs` (`proxy_url`, `chromium_command_args`)
- `crates/api-server/src/queries.rs` (`egress_proxy_enabled`), `v4b.rs` (`drop_egress`)
- `crates/policy-security/src/sandbox.rs` (`egress_proxy` env injection)
