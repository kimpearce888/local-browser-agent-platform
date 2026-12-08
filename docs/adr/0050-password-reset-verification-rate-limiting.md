# ADR-050: DEBT-04 — Password Reset, Email Verification, Rate Limiting (Honest OOB-Free Design)

- **Status:** Accepted (2026-12-08)
- **Task:** DEBT-04 (TODO "Post-v1.0 Recorded Deferrals"; deferred by ADR-043: "Password reset flows, email verification, rate limiting: future ADRs").
- **Extends:** ADR-043 (IAM plane: iam_users, Argon2id, SHA-256 token hashing, hash-chained audit), ADR-047 (scope family + fail-closed middleware), cluster enrollment-token pattern (ADR-042: admin mints a single-use token, delivery is out-of-band).
- **Handover constraint honored:** out-of-band token DELIVERY is out of scope — no SMTP, no email integration. Tokens are surfaced through the admin API/console, exactly like cluster enrollment tokens.

## Context

The IAM plane has password LOGIN (Argon2id verify) but no recovery or
verification flow: a forgotten password is unrecoverable, an email
address is never verified, and `login_password` has no rate limit — a
credential-stuffing loop hits the store unbounded, and every attempt
burns an Argon2id KDF (19 MiB, t=2) per guess, which is also a cheap
DoS amplifier.

## Decision

### 1. Token flows reuse the enrollment-token pattern (honest, stub-free)

- `mint_password_reset(actor, user_id, ttl)` — an admin (or the
  console) mints a single-use token: 256-bit random, `lbap_rst_` +
  48 hex; only `token_hash` (SHA-256) is stored. The caller receives
  the raw token ONCE and delivers it out-of-band (the enrollment-token
  contract). Audited: `iam.password_reset.minted`.
- `consume_password_reset(token, new_password)` — a PUBLIC route (no
  credential — the caller is locked out by definition), rate-limited:
  single-use + unexpired token → rewrite the Argon2id hash, mark the
  row consumed, and **revoke every API token the user owns**
  (credential rotation: a reset that leaves old tokens valid is half a
  reset). Audited: `iam.password_reset.consumed`.
- Unknown/expired/used tokens all answer the SAME generic rejection
  (`TokenRejected`) — no oracle for token validity.
- `change_password(user_id, old, new)` — self-service WITH credential
  in hand (api:write); no token delivery needed at all. Audited.

### 2. Email verification is a STATE MACHINE, not an email sender

`iam_users.email_verified` (SQLite INTEGER / PG BOOLEAN) with a
behavior-preserving default:

- Admin-created users (and every pre-existing row via ALTER) default
  to `verified` — today's behavior is exactly "the admin vouches for
  the address", so the column must NOT silently lock anybody out.
- `mint_email_verification(actor, user_id, ttl)` — the explicit act of
  saying "this address now needs proof": sets `email_verified = 0`
  (pending) and returns the single-use token. Audited.
- `consume_email_verification(token)` — public route, rate-limited;
  single-use + unexpired → `email_verified = 1`. Audited.
- Login is NOT gated on `email_verified` in this ADR (enforcement is a
  deployment policy, future work, recorded) — the state exists, the
  flow is real, nothing breaks.

### 3. Rate limiting: fixed-window counters in the store, no background jobs

`iam_rate_limits(bucket TEXT PK, window_start BIGINT, count)` —
`rate_limit(db, bucket, limit, window_ms)` increments and rejects with
a NEW error variant `RateLimited(bucket)` when the window's count
would exceed `limit`. Fixed window over token bucket/sliding window:
trivially correct, zero background tasks, portable across SQLite and
PG; the burst-boundary weakness (2× limit across a window edge) is
recorded and accepted for these limits. Wired at:

- `login_password` — bucket `login:{email}`, EVERY attempt counted
  (successes too — the point is bounding KDF work per address);
- `consume_password_reset` — bucket `password-reset` (global);
- `consume_email_verification` — bucket `email-verify` (global).

Windows expire lazily on next touch (no sweeps).

### 4. Wire surface (api-server `management_router` + middleware)

- `POST /api/v1/iam/users/{id}/password-reset-token` — `iam:admin`
  → `{token}` (displayed once).
- `POST /api/v1/iam/password-reset` — PUBLIC + rate-limited
  `{token, new_password}` → `{email}`.
- `POST /api/v1/iam/password` — authenticated, `api:write`,
  `{old_password, new_password}` (actor from the token).
- `POST /api/v1/iam/users/{id}/email-verification-token` — `iam:admin`
  → `{token}`.
- `POST /api/v1/iam/email-verify` — PUBLIC + rate-limited `{token}`.
- Public-route list grows by exactly the two public consumers; scope
  map grows the two admin mints (`iam:admin`) and the self-service
  change (`api:write`). No new ControlPlaneState fields.

### 5. Storage parity

One new SQLite migration (13) and one PG migration (5), semantically
identical: the column + `iam_password_resets` + `iam_email_verifications`
+ `iam_rate_limits`. Every new `IamStore` function has a PG twin tested
by the parity suite on REAL PostgreSQL (same audit-chain format — the
audit hash inputs never include the seq, so chains stay portable).

### 6. Tests (REAL)

- SQLite: mint→consume happy path; single-use (replay rejected);
  expiry (tiny TTL); wrong token = same generic error; reset revokes
  ALL api tokens (mint token, reset, old token authorize fails); audit
  chain verifies (ADR-043 format untouched); login rate limit REALLY
  rejects attempt N+1 (real Argon2id on the happy path); email state
  machine (mint flips to pending, consume flips back).
- PG parity: the same functions on real PostgreSQL, incl. rate-limit
  rejection + audit chain.
- api-server wire: real HTTP — admin mint with a scoped token, public
  consumption, 401/403 shape, rate-limited public route, self-service
  change with wrong old password rejected.

## Consequences

- The last recorded post-v1.0 deferral is paid; ADR-043's sentence
  "future ADRs" is now true: the flows exist, with honest scope.
- Password resets rotate API tokens — teams relying on long-lived
  tokens must re-mint after a reset (recorded behavior, not a bug).
- Email verification is infrastructure-ready but not login-enforcing —
  a deliberate, recorded policy choice.
