# ADR-028: Session Share Links — Expiring Revocable Capability URLs (M2-07)

**Status:** Accepted · **Date:** 2026-12-06 · **Milestone:** M2-07
**Complements:** ADR-022 (durable layer), ADR-026/027 (browser lifecycle + live viewer), ADR-023 (v4 facade)

## Context

The vendored Cloud V4 surface declares exactly three share operations —
`GET/POST/PUT /api/v4/sessions/{session_id}/share` — with
`SessionShareInfo { id, shareToken, sessionId, isActive, viewCount,
createdAt, shareUrl }` and a single-field `SessionShareUpdateRequest {
isActive }`. The SDK (3.12.x) pins two behavioural facts its docstrings
make contract: `create_share` is "reusing its token if one exists", and
`get_share` maps JSON null to "never shared". M2-02 stubbed these routes
with honest 501s; this ADR replaces the boundary with the real thing.

## Decision

### 1. One durable row per session, token reuse by upsert

Migration 6 adds `share_links`: `id`, `session_id` (UNIQUE — the one-row
model), `share_token` (UNIQUE, 32-hex from a uuid v7 simple form),
`is_active`, `view_count`, `expires_at` (nullable), timestamps.
`ShareStore::create_or_enable` is an `INSERT … ON CONFLICT(session_id)
DO UPDATE` that keeps the existing token, re-activates and opens a fresh
TTL window — exactly the SDK's "enable, reusing its token" semantics.
Rotation is deliberately absent: a stable capability URL is what makes
the share link usable.

### 2. Read-time truthfulness beats stored flags

`isActive` in every API view is `effectively_active(now)`:
`is_active AND (expires_at IS NULL OR now < expires_at)`. An expired link
reports `isActive=false` without any write, and every capability route
re-checks the same predicate before serving. `PUT isActive=false` is a
durable revoke; `PUT isActive=true` is a re-grant (fresh TTL). The TTL
comes from `ControlPlaneConfig.share_ttl_secs` (env
`LBAP_SHARE_TTL_SECS`, default 24h; 0 = never expires) and is stored on
the row, so expiry survives restarts and is auditable in SQL.

### 3. shareUrl is a real capability URL, not decoration

`shareUrl = http://{Host}/api/v4/share/{token}` — and the URL works. Two
local routes (outside the vendored management surface) consume the token:

- `GET /api/v4/share/{token}` — self-contained HTML page; renders only
  for known, active, unexpired tokens (else honest 404) and counts one
  human view (`view_count += 1`).
- `GET /api/v4/share/{token}/session` — the page's JSON data source:
  session id/status/title/task, view count, and `viewerUrl` wired to the
  M2-06 per-session live viewer when a real browser tree is running.

Sharing a live browser session therefore surfaces the real screencast
through the capability URL; a plain agent session shares its summary.

### 4. Session lifecycle owns its share

`cascade_delete_session` (DELETE + ZDR purge) removes the share row, so
a purged session's capability URL stops resolving everywhere — the ZDR
guarantee extends to share links.

## Consequences

- The SDK gate's share legs moved from declared 501 gaps to real
  assertions (49 PASS / 2 EXPECTED-FAIL — the integrations legs are the
  remaining declared gaps).
- `viewCount` counts human page renders, not API reads or the page's own
  JSON fetch.
- CAPTCHA/challenge detection (the other half of the TODO M2-07 bullet)
  is NOT in this ADR — it stays open as follow-up work.
- Challenge: the HTML page fetches `./session` relative to the token URL,
  so it works unchanged on any loopback/LAN host.

## References

- `crates/storage/src/share.rs` (ShareStore + read-time truthfulness + unit tests),
  `crates/storage/src/migrations.rs` (migration 6)
- `crates/api-server/src/v4.rs` (`get_share`, `create_share`, `update_share`,
  `share_capability_page`, `share_capability_session`, `share_page_html`)
- `crates/api-server/tests/v4_compat.rs` (`share_lifecycle_create_revoke_reenable_rotate_and_purge`,
  `share_unknown_and_never_shared_are_honest_404s`, `share_ttl_expiry_is_enforced_at_read_time`,
  `share_of_a_live_browser_session_exposes_the_real_viewer`,
  `share_schema_round_trip_matches_the_vendored_contract`)
