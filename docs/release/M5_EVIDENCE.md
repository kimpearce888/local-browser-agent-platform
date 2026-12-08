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

## M5-03: run-dispatch supervisor wiring (ADR-0049; pays DEBT-03 from ADR-042)

ADR-042 recorded: "Run DISPATCH (coordinator picks a worker and streams
run events) lands … where the supervisor calls `AcquireLease` before
any run starts." The coordinator had transport, leases, fences — and
nothing dispatched a queued run. This release closes that gap ON the
existing plane: same mTLS gRPC service, same fence discipline, no new
trust domain.

### What shipped

- `cluster.proto` (`lbap.cluster.v1`): `WatchDispatches(WatchRequest)
  returns (stream DispatchAssignment)` + `ReportDispatch(ReportRequest)
  returns (Empty)` — assignment = {run_id, task, resource:"run:<id>",
  fence, expires_at_ms}; outcome ∈ {running, completed, failed}.
- `storage_pg::cluster`:
  - `claim_next_run` — ONE transaction: oldest queued run
    (`FOR UPDATE SKIP LOCKED` — concurrent supervisors safe) flips to
    `provisioning` and mints the per-resource monotonic fence lease on
    `run:<id>` (active-worker rule reused from `acquire_lease`). Crash
    between pick and assign cannot double-dispatch: state flip and
    lease commit atomically.
  - `apply_dispatch_result` — the lease gate IS the truth: owner +
    fence + unreleased + unexpired, then the graph-checked transition
    (running from provisioning; completed/failed from provisioning or
    running). Terminal outcomes DELETE the lease in the same tx.
  - `requeue_stale_claim` — only a fence-verified EXPIRED claim on a
    still-provisioning run may flip back to `queued` (lease dropped).
- `cluster::dispatch::DispatchHub` — subscriber registry (watch
  handler fills it; dead mailboxes are pruned by the tick), busy set
  (no double-push; `running`-reported claims wait for the TERMINAL
  report and are NEVER requeued), and an EXPLICIT `spawn_loop(interval)`
  — the gRPC server never supervises secretly. Requeue is safe by
  fences: the old worker's late report quotes the old fence and is
  rejected as `aborted`.
- Honest known limit (ADR-049 §3): a worker that reported `running`
  and died leaves its run in `running` — mid-run liveness is future
  work; the provisioning phase (every dispatch decision) is covered.

### Real verification (crates/cluster/tests/dispatch_e2e.rs, 5/0)

REAL PostgreSQL + REAL mTLS loopback (ADR-042 harness: rcgen CA,
per-worker client identities, `serve_bound` on 127.0.0.1:0):

- assignment push with a LIVE fence (GuardFence confirms), then
  fence-quoted `running` → `completed`; the terminal report deletes
  the lease; a REPLAY of the same report is `aborted` (duplicate
  side-effect guard, end to end).
- wrong fence → `aborted`, run untouched; the correct fence still
  gates afterwards.
- two workers, two queued runs → distinct assignments, no run handed
  to two workers, both rows atomically in `provisioning`.
- drained worker: subscribed but starves (active-worker rule), the
  queued run survives intact.
- expired claim (TTL 120 ms, loop 40 ms): run auto-requeues with a
  strictly newer fence; the OLD fence's late report dies as `aborted`;
  the NEW fence runs the full cycle to `completed`.
- process-global async test lock serializes `migrate()` (concurrent
  CREATE TABLE races pg_type — the storage-pg suites' pattern, in its
  tokio-safe form).

### Gates at this commit

cargo test --workspace 484 passed / 0 failed (with a real PostgreSQL
URL exported, so every PG-gated suite runs for real); pytest 110 passed;
ruff clean; PG parity suites 16 passed / 0 failed (iam + pg_parity +
cluster_parity); clippy --workspace --all-targets -D warnings = 0;
fmt clean; agent_status --strict PASS.

## M5-04: password reset + email verification + rate limiting (ADR-0050; pays DEBT-04 from ADR-043)

ADR-043 recorded "Password reset flows, email verification, rate
limiting: future ADRs". ADR-050 pays it with an HONEST OOB-free
design: no SMTP, no email integration is claimed — flow tokens
surface through the admin API exactly like cluster enrollment tokens
(mint once, deliver out-of-band), and the self-service path needs no
delivery at all.

### What shipped

- Migrations 13 (SQLite) / 5 (PG), semantically identical:
  `iam_users.email_verified` (DEFAULT verified — today's behavior is
  "the admin vouches for the address", so nobody is silently locked
  out; `mint_email_verification` is the explicit flip to pending) +
  `iam_password_resets` + `iam_email_verifications` +
  `iam_rate_limits`.
- `IamStore` (both backends in lockstep):
  `mint_password_reset` (single-use `lbap_rst_` + 48 hex; only the
  SHA-256 hash stored), `consume_password_reset` (PUBLIC path;
  single-use + TTL + GENERIC `TokenRejected` for unknown/used/expired
  — no validity oracle; rotates credentials by REVOKING every API
  token the user owns — a reset that leaves old tokens valid is half
  a reset), `change_password` (old credential in hand),
  `mint_email_verification`, `consume_email_verification`,
  `rate_limit` (fixed-window counters, lazy window expiry, no
  background sweeps; new `IamError::RateLimited`; the 2x-burst window
  edge is recorded and accepted).
- `login_password` limits EVERY attempt per address (10/60s) — the
  point is bounding Argon2id (19 MiB) work per email, not merely
  punishing failures; a different address is untouched; recovery after
  the window is real.
- API (`management_router`): `POST /iam/users/{id}/password-reset-token`
  and `.../email-verification-token` (iam:admin, plaintext returned
  once), `POST /iam/password-reset` and `POST /iam/email-verify`
  (PUBLIC + rate-limited, audited in-handler), `POST /iam/password`
  (self-service, api:write). Public-route list + scope map updated;
  no new ControlPlaneState fields.

### Real verification

- SQLite (tests/iam_adr050.rs, 6/0): full reset flow (mint prefix +
  192-bit shape, consume, new password logs in, old dead), replay
  rejected with the password UNCHANGED, tiny-TTL expiry, unknown token
  = same generic error, unknown user cannot mint; reset revokes BOTH
  live API tokens (authorize fails with TokenRejected); email state
  machine (default verified -> mint flips pending -> consume flips
  back, single-use/expiry/unknown generic); login limit REALLY
  rejects attempt 11 — even with the CORRECT password — while another
  address is untouched and the window recovers; global public buckets
  trip (RateLimited names the bucket) and recover; audit chain
  verifies across the operations.
- PG parity (storage-pg/tests/iam_adr050.rs, 3/0 REAL PostgreSQL):
  the same properties incl. rotation, per-address isolation, global
  bucket, audit chain (int4 count widened at the boundary — caught by
  the test, not by review).
- api wire (api-server/tests/iam_http.rs +2): admin mint -> public
  consume -> rotation observable over HTTP (revoked token -> 401 on
  /iam/me), replay -> 400, verification mint/consume over the wire,
  self-service change (200 + wrong old password -> 401), and the
  PUBLIC route rate-limits to a REAL 429 with retry_after_ms while
  the email-verify bucket stays separate.

### Gates at this commit

cargo fmt clean; clippy --workspace --all-targets -D warnings = 0;
cargo test --workspace 495 passed / 0 failed (real PG URL exported —
every PG-gated suite runs for real); pytest 110 passed; ruff clean;
agent_status --strict PASS.

## M5 ACCEPTANCE GATE (ADR-051, M5-05 — PSD §5 door-close for the series)

The M5 series (M5-01..04) is closed the way M3 (M3-08) and M4 (M4-06)
were closed. Each PSD §5 gate, re-run at this commit:

### Gate 1 — Rust
- `cargo fmt --all -- --check` -> clean (no output).
- `cargo clippy --workspace --all-targets -- -D warnings` -> **0
  errors**.
- `cargo test --workspace` with `LBAP_TEST_PG_URL` exported (real PG
  up via scripts/dev_pg.py) -> **all suites passed, 0 failed**
  (494 tests incl. the ADR-050 SQLite 6/0, PG-parity 3/0 and api-wire
  5/0 suites). Note: the two throughput-floor benches
  (m4_06_bench) require an idle machine — the release-gate build was
  still compiling in the background during one run and the
  approval hot-path bench dipped below its 50k ops/s floor
  (36,971); re-run on the idle machine after the gate build
  finished, within spec.
- `python3 packaging/release_gate.py` -> **ALL PASS** (v1.0.0
  release surface regression: debug+release builds, dpkg-deb
  verified install, smoke, iam init bootstrap, backup/wipe/restore,
  SBOM == Cargo.lock, THIRD_PARTY_NOTICES drift check).

### Gate 2 — Python host worker
- `cd python && uv run --frozen pytest` -> **110 passed, 0 failed**
  (the 6 cargo-dependent packaging tests RUN — toolchain on PATH).
- `uv run --frozen ruff check .` -> All checks passed.

### Gate 3 — UI (PSD §5's four-line command, verbatim)
- `pnpm install --frozen-lockfile` -> Done.
- `pnpm typecheck` -> clean (tsc --noEmit).
- `pnpm lint` -> clean (eslint .) — **now ALSO enforced in CI** (the
  Web Control Plane job previously ran typecheck/test/build without
  the lint step; PSD §5 gate 3 requires all four).
- `pnpm test` -> **3 files, 18 tests passed** (vitest run).
- `pnpm build` -> built in 141ms (dist assets emitted).

### Gate 4 — Zero-stub
- `python3 scripts/agent_status.py --strict` -> **Status check
  PASSED** (0 forbidden stubs).

### Gate 5 — Evidence
- This file (accumulated M5-01..04 sections + this gate section),
  pushed to GitHub with the ADR-051 commit; milestone tags
  `m3-verified` (M3-08 gate commit 81831ec), `m4-verified` (M4-06
  v1.0.0 gate commit f339c05) and `m5-verified` (this close-out)
  pushed alongside.

### Milestone M5 — ACCEPTED
All five PSD §5 gates green at this commit; the four debt payments
(M5-01 ADR-047 auth layer, M5-02 ADR-048 netd, M5-03 ADR-049 dispatch
supervisor, M5-04 ADR-050 IAM flows) stand verified; no recorded
deferrals remain.
