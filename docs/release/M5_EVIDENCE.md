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
