# ADR-060: Proxy Providers & the Authenticated Local Chain Proxy (M7-04)

## Context
`PATCH /api/v4/browsers/{id}/proxy` shipped as a `501` ("providers arrive with M2-06");
sessions reported hardcoded `proxyUsedMb: "0.00"` / `proxyCost: "0.00"`. ADR-034 gave
every session a SECURITY egress gateway (route policy), but no upstream provider
support: no CRUD, no health checks, no rotation, no byte accounting.

## Decision
1. **Provider registry** (`storage::ProxyProviderStore`, table `proxy_providers`):
   `direct` | `http` (HTTP(S) CONNECT) | `socks5` (RFC 1928), optional user/pass,
   BYO `country` + `sticky` metadata, optional declared `costPerGbCents`, health
   state (`unknown|healthy|unhealthy|disabled`) + latency from real probes.
2. **Authenticated chain proxy** (`policy_security::chain`): ONE loopback endpoint
   per session for its whole life. Client -> local endpoint (token auth: Basic
   `<token>:*` or `Bearer <token>`; `None` = loopback trust for the browser itself,
   which cannot speak Proxy-Authorization — the 127.0.0.1 binding is the boundary,
   same model as every other LBAP local service) -> upstream provider (direct dial /
   CONNECT-through-HTTP with upstream auth / hand-rolled SOCKS5 client). Bytes are
   counted in both directions on every tunnel (`ChainStats.bytes_in/bytes_out/
   connections`).
3. **Live rotation**: assignment when a chain exists = `set_upstream` behind the
   SAME endpoint — the browser never relaunches. A NEW assignment after launch
   reports `effectiveAtLaunch: false` (the endpoint serves future traffic;
   Chromium's `--proxy-server` is fixed at birth).
4. **Launch-time assignment** wins over the egress policy gateway: `POST
   /api/v4/browsers` with `proxy: {mode: managed|custom, ...}` spawns the chain
   BEFORE the browser and points `--proxy-server` at it; metadata records
   `proxyOverridesEgress`.
5. **Honest accounting**: `GET /api/v4/browsers/{id}/proxy` and the session view
   (`proxyUsedMb` / `proxyCost` / `proxyBytes`) read the RUNNING chain's counters;
   cost = bytes × provider's declared cents-per-GB. Zeroes when no chain — never
   invented numbers.
6. **Health checks run through the REAL chain** (spawn_chain_proxy + reqwest via
   the local endpoint), so HTTP and SOCKS5 upstreams are both genuinely probed;
   result persisted (`record_health`).

## Rejected
- Repurposing the ADR-034 egress gateway as the provider chain (it is a policy
  layer, not a dialer; composition would hide which layer failed).
- Chromium-side auth (unsafe `--proxy-server=user:pass@`); token auth lives on the
  local endpoint instead.
- reqwest's SOCKS feature (not enabled workspace-wide); the hand-rolled SOCKS5
  client is dependency-free and unit-tested against a real SOCKS5 server.

## Verification
- Unit (policy-security): 4 tests — token auth + 407 + byte counting over a REAL
  CONNECT upstream + echo target; live rotation behind one endpoint; SOCKS5 dial;
  `Upstream::parse` spec shapes.
- REAL e2e leg 3 (runner_e2e): provider CRUD, health probe (19-30 ms through the
  chain), launch-time custom assignment, a REAL DevTools-driven page load through
  browser -> chain -> upstream -> fixture (674,671 bytes counted), managed-mode
  rotation on the same port, direct teardown.
