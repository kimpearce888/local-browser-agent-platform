# Browser Use Cloud V4 OpenAPI — Vendored Provenance Record

| Field | Value |
|---|---|
| Source URL | `https://docs.browser-use.com/cloud/openapi/v4.json` |
| Fetched At (UTC) | 2026-12-04T19:57:00Z |
| File | `docs/reference/browser-use-cloud-v4.openapi.json` |
| SHA-256 | `5f71836be641f3488deb7c3ff963ac2c5905bdeaa1f1f7eab8b1f5b35c084c27` |
| Size (bytes) | 304214 |
| OpenAPI Version | 3.1.0 |
| API Title | Browser Use Public API v4 |
| API Info Version | 4.0.0 |
| Path Count | 36 |

## Verification Notes

- The fetched document was parsed as JSON successfully and identifies itself as
  OpenAPI **3.1.0** titled **Browser Use Public API v4** (info.version `4.0.0`)
  with **36 top-level paths**.
- This file is vendored **once** in Milestone 0 (task M0-04) and is treated as
  immutable reference material thereafter. LBAP's `/api/v4` compatibility facade
  (Milestone 2, task M2-02/M2-03) is verified route-by-route against this exact
  snapshot; it is NEVER fetched at runtime.
- Re-verification procedure for future milestones: re-download from the source
  URL, recompute SHA-256, and if the hash differs, open a new provenance record
  section below (append-only), bump the LBAP internal parity baseline, and
  record the change in `.agent/memory/RESEARCH_NOTES.md`.

## Re-Verification Ledger (Append-Only)

| Date (UTC) | SHA-256 | Result |
|---|---|---|
| 2026-12-04T19:57:00Z | `5f71836be641f3488deb7c3ff963ac2c5905bdeaa1f1f7eab8b1f5b35c084c27` | Initial vendor (M0-04) |
