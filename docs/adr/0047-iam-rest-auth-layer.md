# ADR-047: M5-01 IAM REST Auth Layer — Opt-In Bearer-Token Middleware on the api-server, Always-On Admin Surface, Audit-Every-Authorize

- **Status:** Accepted (2026-12-08)
- **Task:** M5-01 — recorded deferral of ADR-043 (§Decision, line 43): "Wire-level HTTP middleware/session cookies for the REST surface land with M4-05 packaging (ADR-043 delivers the complete IAM plane as a library + CLI; the api-server grows a thin auth layer there)." M4-05 delivered packaging only — the layer was never wired: `authorize_api_token` appears **zero times** in `crates/api-server`, so the HTTP surface accepted everything.
- **Extends:** ADR-043 (IAM stores, scope algebra `require_scope`, hash-chained audit), ADR-023/024 (the /api/v4 compat surface and its live-SDK evidence), PSD §3.4 (loopback-first control plane).

## Context

The v1.0.0 release ships a complete IAM plane (users, RBAC, scoped API
tokens, OIDC+PKCE, hash-chained audit) that is reachable ONLY through
the CLI and libraries. The HTTP API — the surface every real client
uses — had no authentication at all. That was an honest, recorded
deferral, not an accident; but it is now the highest-priority recorded
debt, and it must be paid WITHOUT breaking two pieces of verified
evidence: the M1-10 local web UI and the M2-03 SDK compat gate (43
PASS against an unauthenticated loopback server).

## Decision

### 1. Opt-in enforcement, always-on admin surface

- `LBAP_IAM_REQUIRED=1` turns on enforcement for everything except
  public routes (`/healthz`, `/api/v1/meta`). Default OFF: loopback-
  first local behavior is preserved byte-for-byte — the UI and the
  SDK harness evidence remain valid, and an operator opts into auth
  deliberately (documented in the admin guide).
- The NEW management surface `/api/v1/iam/*` is **always enforced**
  regardless of the flag: minting tokens or creating users on an
  open API would be a hole even in local mode. It requires a token
  with scope `iam:admin` AND whose user row has `platform_admin=true`.

### 2. One middleware, route-family scope map

`crates/api-server/src/iam_auth.rs` — a single `axum` middleware
(`middleware::from_fn_with_state`) mounted over the whole control-plane
router:

- Extract `Authorization: Bearer lbap_<64hex>`; anything else is
  401 with a typed reason list (`missing_token`, `malformed_token`).
- Resolve the route's required scope from a static prefix map
  (e.g. `POST/DELETE` under `/api/v1/runs` → `runs:write`; `GET` →
  `runs:read`; `/api/v4` mirrors the same families; viewer WS →
  `sessions:read`). `require_scope` (ADR-043) does the grant check —
  `*` and prefix segments honored, case-insensitive.
- `IamStore::authorize_api_token` is the single gate: hash lookup,
  revoked/expired/owner-disabled refused (401 `token_invalid`),
  insufficient scope 403 `scope_denied` (naming the needed scope).
- **Every authorize is audited** through `IamStore::audit` — allowed
  and refused alike (401s without a parsable token are audited as
  actor-less). The audit chain therefore proves both what the API
  served and what it refused.
- Admin routes additionally re-load the user row and require
  `platform_admin == true` (403 `not_platform_admin` otherwise) — a
  `runs:*` token cannot mint an `iam:admin` token.

### 3. Management surface (`/api/v1/iam/*`)

- `POST /api/v1/iam/users` — create user (admin; password optional).
- `POST /api/v1/iam/tokens` — mint a scoped token for a user (admin;
  scopes validated at mint time by the store; plaintext returned
  once, exactly like the CLI).
- `GET /api/v1/iam/me` — whoami: the caller's user + the token's
  name/scopes. It sits under the admin prefix, so ADMIN tokens see it;
  client whoami is the SAME contract over the generic `api:read`
  family scope (the minting convention every client token carries).
- `GET /api/v1/iam/audit/verify` — audit-chain verification endpoint
  (admin) so an operator can prove chain integrity over HTTP.

### 4. Testability without env races

`control_plane_router()` gains an explicit-argument variant
(`control_plane_router_in(data_root, iam_required)`); the env-reading
path delegates to it. `spawn_serve_with(addr, data_root, iam_required)`
is the new integration-test seam — `spawn_serve` keeps its signature
(env defaults, OFF) for every existing caller. Tests seed the REAL
store (`create_user` platform admin + `create_api_token` with real
scopes) and drive the REAL HTTP surface end to end: 401 without
token, 401 revoked token, 403 wrong scope (naming the needed scope),
403 non-admin on the admin surface, 200 happy paths, `/healthz` open
in both modes, audit chain verifies and contains the authorize rows.

## Consequences

- ADR-043's debt is paid; the IAM plane is now reachable from real
  clients over the same surface they already speak.
- Remaining recorded deferrals are registered in `TODO.md` under a
  "Recorded deferrals (post-v1.0)" section — each citing its source
  ADR (lbap-netd ← M4-05/PSD §3.4; cluster run-dispatch supervisor ←
  ADR-042; password reset + rate limiting ← ADR-043 future ADRs) — so
  the backlog stays derivable, not invented.
- Cookie/OIDC session middleware for browser-origin UI auth is NOT in
  this layer (ADR-043 defers it to future ADRs with password reset
  and rate limiting); bearer tokens are the only credential on the
  REST surface.
