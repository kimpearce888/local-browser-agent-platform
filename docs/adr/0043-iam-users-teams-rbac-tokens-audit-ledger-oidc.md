# ADR-043: M4-03 Multi-User IAM — Users/Teams/RBAC, Scoped API Tokens, Hash-Chained Audit, Usage Ledger, OIDC+PKCE, Backup/Restore

- **Status:** Accepted (2026-12-07)
- **Task:** M4-03 — "Implement Multi-User Auth, Teams, RBAC, Scoped API Tokens, OIDC+PKCE SSO, Audit Trail (append-only export), Usage/Budget Ledger, and Backup/Restore CLI & verification."
- **Extends:** ADR-041 (dual storage backends with parity suites), ADR-030-family (secrets-vault argon2), ADR-033 (Cloud V4 REST surface). PSD §3.2 (api-server: OAuth2+PKCE, sharing), PSD §4 (multi-user).

## Context

M1–M3 are single-user: the local control plane trusts whoever can reach localhost. M4 makes LBAP a multi-user deployment: several humans, teams, least-privilege automation tokens, tamper-evident audit history, spend control, and enterprise SSO. The PSD names the capabilities but not the data model, algorithms, or wire behavior. The existing `teams` crate is AGENT-team DAG orchestration (M3-07) — human org units are a NEW domain and must not be squeezed into it.

## Decision

### 1. New crate `crates/iam` — the identity plane, storage-agnostic like `storage`/`storage-pg`

- `api-server` stays thin (wiring lands with M4-05 packaging), same discipline as `cluster` (ADR-042). `iam` speaks the `storage::Store` abstraction so BOTH sqlite and PostgreSQL backends get the full feature set with ONE code path, plus the established parity suites prove backend equivalence on REAL servers.
- Reuses workspace argon2 0.6 (as secrets-vault does) for password hashing.

### 2. Data model (migration 004 in BOTH backends; parity-tested)

- `iam_users(id PK, email UNIQUE, display_name, password_hash NULL — OIDC-only users have none, platform_admin 0/1, status active|disabled, created_at)`
- `iam_teams(id PK, name UNIQUE, created_at)`; `iam_memberships(user_id, team_id, role, PK(user,team))` — role ∈ owner|admin|member|viewer.
- RBAC = role→permission SET evaluated in code: `can(role, permission)` with permissions `View`, `Run`, `Edit`, `ManageMembers`, `ManageSecrets`. owner/admin get Manage*; member gets Run/Edit/View; viewer gets View. `platform_admin` implies everything platform-wide. Honest simplicity over a five-table ACL forest; the check function is exhaustively tested.
- Tokens: `iam_api_tokens(id, user_id, name, token_hash UNIQUE, scopes TEXT JSON array, created_at, expires_at NULL, revoked_at NULL, last_used_at NULL)`.
- Audit: `iam_audit_log(seq, ts_ms, actor_user NULL, actor_token NULL, action, resource, detail JSON, prev_hash, hash)` — hash = SHA-256 over the canonical row + prev_hash → tamper-evident chain; append-only (no UPDATE/DELETE path exists in code, asserted by tests).
- Ledger: `iam_usage_ledger(id, ts_ms, user_id, team_id NULL, kind runs|agent_tokens|browser_minutes, amount REAL, note)`; `iam_budgets(team_id PK, monthly_limit)`.

### 3. Scoped API tokens — SHA-256 hash, NOT argon2 (deliberate)

- Tokens are 256-bit random (`lbap_` + 64 hex). Lookup by `token_hash = SHA256(token)` — O(1) indexed, no per-request password-grade KDF. Argon2 is for LOW-entropy secrets (passwords); for 256-bit tokens a plain hash is cryptographically sufficient (the token cannot be brute-forced even offline) and keeps request auth fast. This asymmetry is deliberate and documented.
- Scopes are dot-form strings checked by `require_scope(granted, needed)` with `*` wildcards on segments (`runs:*` covers `runs:write`; `*` covers all). Revocation and expiry enforced at every authorize; `last_used_at` stamped. Verifying a token also audits an `auth.api_token` event.

### 4. OIDC+PKCE SSO — real JWT verification against a REAL IdP in tests

- Flow: build authorize URL with `state` + `code_verifier`/`S256` `code_challenge` (RFC 7636), exchange the code at the token endpoint (HTTP POST, body auth), then VERIFY the `id_token`: signature via JWKS (`jsonwebtoken` 12.0.0, EdDSA-Ed25519 in tests — verified live), issuer/audience/exp claims enforced. A MOCK IdP (axum server in the test) mints REAL ed25519-signed JWTs and serves JWKS — the verification path is genuine crypto, not a stub. Login binds/creates the user by email claim; OIDC-only users get `password_hash = NULL`.
- The JWT secret/JWKS URL/issuer live in the secrets vault at deployment time (ADR-033), never in code or tests-as-facts.

### 5. Backup/Restore + verification

- `iam::backup(store) -> IamSnapshot` (all IAM tables, versioned JSON) and `restore(store, snapshot) -> RestoreReport` (counts per table, audit-chain RE-VERIFIED after restore — a restored tampered chain is reported, not silently trusted). CLI: `lbap iam backup --out FILE` / `lbap iam restore --in FILE` / `lbap iam verify` wired into `mcp-cli` (the CLI home per PSD §3.5).

### 6. Honest scope boundary

- Wire-level HTTP middleware/session cookies for the REST surface land with M4-05 packaging (ADR-043 delivers the complete IAM plane as a library + CLI; the api-server grows a thin auth layer there). Password reset flows, email verification, rate limiting: future ADRs. No TLS termination here (reverse proxy is a deployment concern).
- The audit chain is tamper-EVIDENT (any mutation breaks verification) — not tamper-PROOF (an attacker with DB write access can rewrite the whole chain consistently; mitigation is off-box log export, which the export function provides).

## Consequences

- New pinned deps (verified live on crates.io 2026-12-07): jsonwebtoken 12.0.0 (EdDSA), ed25519-compact 2.6.1 (test IdP keys), sha2/hex already in workspace (M4-01), argon2 0.6 (existing). Migration 004 in sqlite AND pg keeps backends in lockstep with parity suites (M4-01 pattern).
- CI: the existing sqlite/pg parity jobs cover iam — no new services.
