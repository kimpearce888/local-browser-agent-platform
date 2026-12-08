# LBAP Manual: HTTP API

Two API generations live side by side: the native control plane under
`/api/v1` and the browser-use-Cloud-compatible plane under `/api/v4`
(ADR-023; the compat surface lets existing browser-use SDK clients run
against LBAP unmodified — the live SDK gate ADR-024 proves it against
the real SDK). All routes are loopback-first behind `LBAP_BIND`; a
reverse proxy should terminate TLS for remote access.

## Health

- `GET /healthz` — liveness (no auth).
- `GET /api/v1/diagnostics` — per-check results (storage, browser path,
  crypto init). Each check reports honestly; a failing check is data,
  not a 500.

## Native control plane (`/api/v1`)

- `POST /api/v1/runs`, `GET /api/v1/runs/{id}`,
  `GET /api/v1/runs/{id}/events` — create runs, poll status, stream
  the event log (including `checkpoint` marks when a handoff times
  out).
- `GET /api/v1/sessions`, `GET /api/v1/browsers`,
  `GET /api/v1/models`, `GET /api/v1/agents`,
  `GET /api/v1/profiles`, `GET /api/v1/skills` — inventory of what the
  host can actually see (discovered LLM routes, installed Chromium,
  skill packs).
- `POST /api/v1/sessions/{session_id}/challenge/solve` — hand a solved
  challenge (CAPTCHA/2FA prompt) to the session.
- `GET /api/v1/viewer/{session}` — the live viewer endpoint
  (WebSocket fan-out of the CDP screencast; read-only unless you hold
  the controller token).
- Secrets: `GET/POST /api/v1/secrets`, `POST /api/v1/secrets/import`,
  `DELETE /api/v1/secrets/{id}` — stored in the vault, referenced by
  id, never echoed back.
- ZDR: `GET /api/v1/zdr/status`, `POST /api/v1/zdr/maintenance` —
  zero-data-retention mode state and maintenance windows.

## Browser-use-Cloud compat (`/api/v4`)

- Runs: `POST /api/v4/runs`, `GET /api/v4/runs/{run_id}`,
  `/status`, `/events`, `POST /api/v4/runs/{run_id}/cancel`.
- Sessions: `GET /api/v4/sessions`, per-session
  `/cost` and `/purge`.
- Profiles: `GET /api/v4/profiles` (persistent, encrypted).
- Approvals: `GET /api/v4/approvals`,
  `POST /api/v4/approvals/{id}/consume` — grants are SINGLE-USE; the
  second consume of one grant is a typed refusal.
- Executions: `GET /api/v4/executions`,
  `POST /api/v4/executions/{id}/resume` — resume requires the digest
  of the parked gate; a changed payload is a `DigestMismatch`.
- Workflows: `POST /api/v4/workflows`, `GET /api/v4/workflows/{id}`,
  `/execute`, `/repair`.
- Teams: `POST /api/v4/teams`, `/execute`, `/tick`, per-task
  `/start` and `/fail`, `/handoffs`.
- Schedules: `POST /api/v4/schedules` via the scheduler tick, per-item
  `/enable`, plus `GET /api/v4/schedules/{id}`.
- Payments: `POST /api/v4/stripe-link` — creates a Link wallet
  session; the response carries wallet status (Link availability,
  amount, currency), never card data.
- Feedback & hooks: `POST /api/v4/feedback`,
  `POST /api/v4/hooks/{token}` — token-scoped inbound webhooks (the
  token IS the capability; rotate it like a password).

## Error shape

Every refusal carries a machine-readable reason list — e.g. an
over-threshold payment returns the threshold and the amount; an
off-domain payment names the host that missed the allow list. The
reasons are the SAME strings the audit chain stores, so what the
client saw is what the audit proves.
