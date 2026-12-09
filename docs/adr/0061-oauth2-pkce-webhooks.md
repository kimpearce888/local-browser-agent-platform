# ADR-061: OAuth2+PKCE Integrations & Signed Outbound Webhooks (M7-06)

## Context
`POST /api/v4/integrations/{provider}/authorize` shipped as a 501; `status` was
hardcoded `is_connected: false`; no event fan-out existed.

## Decision
1. **Real OAuth2+PKCE client** (`integrations_oauth.rs`): authorize URL with
   S256 PKCE (RFC 7636 — verified against the Appendix B vector), single-use
   CSRF `state` (constant-time compared), server-side code exchange WITH the
   verifier, access/refresh tokens sealed into the secrets vault
   (`oauth/{provider}/access-token|refresh-token` — never on the wire, never
   in rows), refresh with rotation, disconnect with optional upstream revoke
   (vault wiped, audit row retained).
2. **Honest configuration contract**: per-provider endpoints/ids come from env
   (`LBAP_OAUTH_<PROVIDER>_CLIENT_ID|CLIENT_SECRET|AUTH_URL|TOKEN_URL|SCOPES|
   REVOKE_URL`). An unconfigured provider answers 400 listing the EXACT missing
   variables — a fake success is worse than a real 400.
3. **Signed outbound webhooks** (`webhooks.rs` + `storage::WebhookStore`):
   endpoints registered with an HMAC secret and an event filter; every
   delivery is `X-LBAP-Signature: sha256=<hex>` over `"{unix_ts}.{body}"` plus
   `X-LBAP-Event/Timestamp/Delivery` headers. Failures retry with exponential
   backoff (2^n s, capped 300s) up to 6 attempts, then DLQ; a 1s background
   retry pump (spawned at serve setup) re-POSTs due deliveries. Full delivery
   ledger queryable per webhook.
4. **Events + bridge**: `run.completed|failed|timed_out|cancelled` (via an
   agent-runtime event hook — the runtime stays db-only), `session.stopped`,
   `approval.created|consumed`, `webhook.test`. `format: "chat"` wraps the
   payload as `{text}` — the generic Slack-compatible messaging bridge for
   handoff/approval notifications.

## Rejected
- Tokens in sqlite rows (the vault is the sealed store; rows carry state only).
- A global signing key (per-endpoint secrets are the webhook norm).
- Emitting from agent-runtime directly (would couple the runtime to
  ControlPlaneState; the hook keeps it db-only and the API owns fan-out).

## Verification
- Unit: PKCE RFC 7636 vector, random verifier shape, state compare, env
  config prefix; HMAC RFC 4231 vector, backoff schedule.
- REAL e2e leg 5: mock IdP (authorize/token/revoke) drives the FULL flow —
  authorize (S256 URL) → IdP code → callback (state verified, code exchanged
  with verifier) → connected + vault sealed (status shows hasRefreshToken,
  tokens never on the wire) → refresh rotates → wrong-state callback refused
  400 → disconnect+revoke wipes the vault. Webhooks: create json/chat/failing
  endpoints → test-delivery → the receiver VERIFIES the HMAC signature → the
  5xx endpoint schedules the backoff retry (ledger queryable) → chat bridge
  carries `{text}`.
