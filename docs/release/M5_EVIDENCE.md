# M5 Evidence — Post-v1.0 Recorded Deferrals

Every task here pays a deferral RECORDED in an accepted ADR or a
completed milestone entry — no invented scope.

## M5-01: IAM REST auth layer (ADR-0047; pays the ADR-0043 deferral)

ADR-0043 (line 43) deferred "wire-level HTTP middleware/session
cookies for the REST surface" to M4-05; M4-05 shipped packaging only,
and `authorize_api_token` appeared ZERO times in the api-server — the
HTTP surface accepted everything. This release pays that debt.

### What shipped

- `crates/api-server/src/iam_auth.rs` — ONE axum middleware over the
  entire control-plane trunk:
  - Bearer `lbap_` tokens validated by the REAL store gate
    (`IamStore::authorize_api_token`) — revocation, expiry, and
    owner-disabled are enforced at EVERY request.
  - Route-family scope map: `POST/PUT/DELETE/PATCH` →
    `<family>:write`, `GET` → `<family>:read`, `/api/v4` mirrors
    `/api/v1` families; UNKNOWN API paths fail CLOSED to the generic
    `api:*` scope so an unmapped route can never skip the gate.
  - `/api/v1/iam/*` management surface (create user, mint token,
    audit verify) is ALWAYS enforced — `iam:admin` scope AND
    `platform_admin` on the owning user — even with the opt-in flag
    off; `/api/v1/iam/me` is the self-service whoami over the
    `api:read` client-token convention.
  - EVERY authorize — allowed AND refused — is written to the
    hash-chained audit log; the response body carries the SAME typed
    reason the audit row stores.
- Opt-in enforcement: `LBAP_IAM_REQUIRED=1`. Default OFF preserves
  the M1-10 local UI and the M2-03 SDK compat evidence byte-for-byte
  (asserted by `default_mode_keeps_loopback_behavior`).
- Env-race-free seams for tests/embedders: `spawn_serve_with(addr,
  data_root, iam_required)` and `control_plane_router_in(root,
  iam_required)`.

### Real verification (crates/api-server/tests/iam_http.rs, 4/0)

A REAL axum server on a loopback port over a REAL sqlite IAM store in
a temp data root, tokens minted by the same store the CLI uses:

- no token → 401 `missing_token` with `needed_scope` in the body;
  malformed bearer → 401.
- admin token (`*` scope) → 200 on protected reads.
- `runs:read` token on `POST /api/v1/runs` → 403 `scope_denied`
  naming `runs:write`; the same token GETs `/api/v1/runs` → 200.
- management surface with the non-admin token → 403; with the admin
  token → 201, and the HTTP-minted token ACTUALLY WORKS on
  `GET /api/v1/sessions` (its `api:read` scope covers it).
- revoked token → 401 `token_inactive`; disabled owner → 401.
- `/healthz` and `/api/v1/meta` public in BOTH modes.
- audit chain verifies over HTTP and contains ≥ 8 `iam.authorize`
  rows including refusals (`"allowed":false`).
- unit scope-map tests: public exemptions, per-family read/write,
  admin surface, unknown-path fail-closed.

### Gates at this commit

cargo test --workspace 474 passed / 0 failed (CARGO_PROFILE_DEV_DEBUG=0);
pytest 104 passed / 6 honest cargo-skips; ruff clean; PG IAM parity
5/0 on real PostgreSQL 16; clippy --workspace --all-targets
-D warnings = 0; fmt clean; agent_status --strict PASS.

## Remaining recorded deferrals (registered in TODO.md)

- DEBT-02 lbap-netd helper (M4-05 / PSD §3.4) — unimplemented.
- DEBT-03 cluster run-dispatch supervisor wiring (ADR-0042).
- DEBT-04 password reset + email verification + rate limiting
  (ADR-0043 future ADRs).

## M5-02: lbap-netd — the loopback egress helper daemon (ADR-0048; pays DEBT-02 from M4-05)

PSD §3.4: "On Ubuntu 24.04 with `apparmor_restrict_unprivileged_userns=1`,
detect honestly and use rootless container / `lbap-netd` helper when
available — never silently downgrade to Trusted Host." The detection
existed; the HELPER did not — `Helpers::probe` counted a socket FILE
as a working egress enforcer. This release builds the daemon and
upgrades the probe to a real handshake.

### What shipped

- `crates/policy-security/src/netd.rs` + `src/bin/lbap-netd.rs`:
  `lbap.netd.v1` — newline-delimited JSON control frames over ONE unix
  socket (`LBAP_NETD_SOCKET`, `LBAP_NETD_TOKEN`,
  `LBAP_NETD_ALLOW=host:port[|ip],...`, `LBAP_NETD_MAX_RELAYS`):
  authenticated handshake (constant-time token compare; the daemon
  NAMES the protocol in its ok-reply, and the client asserts it — a
  silent ok would accept any listener at that path), then the SAME
  socket becomes a raw L4 relay. Deny-by-default: telemetry hosts
  refused BEFORE the allow-list; unlisted hosts refused; blocked
  classes (loopback/RFC1918/CGNAT/link-local/multicast/unspecified/
  v4-mapped-v6/metadata) refused UNLESS the allow-entry pins the IP —
  the operator's explicit whitelist with DNS-rebinding protection
  (resolution must match the pin, else `deny_class:rebind`); DNS is
  resolved server-side immediately before `connect()` (§3.4); live
  relay cap enforced and recovered on release. One relay per
  connection; deny reasons are typed and travel verbatim on the wire.
- Honest scope (ADR-0048 §1): L4 relay — path-level admin-route
  protection (LM Studio model download/unload from untrusted Python)
  stays with the REPL plan's ForbiddenSet + HTTP-layer policy; netd
  guarantees host:port reachability and says so.
- `Helpers::probe` netd leg: file-stat → REAL authenticated handshake
  (2 s timeout). No token configured = unverifiable = false. The same
  standard the `unshare` leg set with its real `unshare -Ur true`.
  `chromium_launch_decision` therefore honors only an ANSWERING netd:
  a live helper satisfies Restricted mode (args, `--no-sandbox`
  filtered); a stale socket file refuses honestly.

### Real verification (crates/policy-security/tests/netd_e2e.rs, 5/0)

REAL unix-socket daemon + REAL upstream TCP echo server:

- policy decisions without a socket: unauthenticated refuse, telemetry
  deny-list beats the allow-list (a posthog.com entry cannot whitelist
  itself in), unlisted refuse, unpinned loopback `deny_class:loopback`,
  pinned loopback allowed (explicit whitelist), pin mismatch
  `deny_class:rebind`.
- over the REAL wire: wrong token → `auth_failed`; unlisted →
  `not_allowlisted`; telemetry → `deny_host:telemetry`; the pinned
  route CONNECTS and relays bytes bidirectionally (echo roundtrip);
  the server reports the resolved target IP.
- probe: live → true; stale socket file → false; missing token →
  false without dialing.
- launch decision: live netd (only helper) → Args (sandbox flags
  filtered); no answering helper → Refused naming the missing helpers.
- live cap: hold one relay → second connect `limit`; release → the
  counter drains and the next connect succeeds.

### Gates at this commit

cargo test --workspace 479 passed / 0 failed; pytest 110 passed /
0 skipped (the 6 cargo-dependent skips RUN once the toolchain is on
PATH — all green); ruff clean; PG IAM parity 5/0 on real PostgreSQL 16;
clippy --workspace --all-targets -D warnings = 0; fmt clean;
agent_status --strict PASS.
