# LBAP Manual: User Guide

Local-first browser automation for people who want agents to DO things
in a real browser — with a human able to watch, pause, and take over at
any moment. Everything runs on your machine (or your self-host stack);
no agent state leaves the host unless you point it at storage you own.

## What you run

Three binaries ship in every package (`packaging/build-linux.sh` builds
them; the Docker image bundles all three):

- **`lbap-api-server`** — the control plane: runs, sessions, queues,
  workflows, approvals, IAM. Listens on `127.0.0.1:8080` by default.
- **`lbap`** — the one-shot CLI: create a run, attach to a live
  session, read status/events, cancel.
- **`mcp-cli`** — exposes the platform as MCP tools for MCP-capable
  agent hosts.

The Python **host worker** (`python/host_worker`) executes agent runs
against a real Chromium through the CDP gateway; the supervisor owns
the browser process tree, so `stop` kills every descendant before the
profile lease is released.

## Your first run

1. Start storage (local defaults): `docker compose -f packaging/compose.yaml up -d postgres minio` — or any Postgres/S3 you point `LBAP_PG_URL`/`LBAP_S3_*` at.
2. Start the control plane: `lbap-api-server` (health: `GET /healthz`).
3. Create a run: `lbap run "find the cheapest flight and hold it"` — the CLI posts to `/api/v1/runs` and follows `/api/v1/runs/{id}/events`.
4. Watch live: open the viewer route `/api/v1/viewer/{session}` in a browser. You see exactly what the agent sees, at the viewport the agent drives.

## The two moments a user cares about

**Watching.** The CDP multiplexer owns a single screencast and fans it
out: to you (adaptive quality, read-only), to the recorder
(wall-clock-paced MP4), and to the HAR collector (secrets redacted —
`Authorization`, `Cookie`, `Set-Cookie`, `Proxy-Authorization`, and
canary values never reach the recording).

**Taking over.** When the agent stalls or asks, you take control with
a bounded handoff (`begin_takeover` returns a waiter; a deadline hit
CHECKPOINTS the run and it continues — the machinery never wedges the
browser). While you drive, the agent's viewport is locked; while the
agent drives, you are read-only. Human text entry goes through
`Input.insertText` bridging (clipboard/IME safe).

## Sessions, queues, schedules

- **Sessions** persist across restarts (`/api/v4/sessions`, cost per session at `/sessions/{id}/cost`, purge at `/sessions/{id}/purge`). Profiles are durable and encrypted at rest.
- **Queues** keep work ordered: durable sessions, workspaces, and run queues survive crashes (M2-01), and the scheduler ticks at `/api/v4/scheduler/tick`.
- **Schedules** (`/api/v4/schedules`) run workflows on a clock; enable/disable without deleting.

## Workflows, teams, and approvals

- **Workflows** (`/api/v4/workflows`) are versioned step lists; execution parks at approval gates and RESUMES by digest — the grant binds the exact action payload, so a changed amount cannot ride an old approval (`/executions/{id}/resume`).
- **Teams** (`/api/v4/teams`) coordinate multiple agent roles with task start/fail and handoff routes.
- **Approvals** (`/api/v4/approvals`) surface everything the engine refused to auto-run; consume a grant once — grants are single-use.

## Payments (what the agent may spend)

The M4 payment plane is approval-gated twice: the target host must be
on the allow list (`LBAP_APPROVAL_ALLOW_DOMAINS`) AND the amount must
stay under `LBAP_MAX_AUTO_PAYMENT_CENTS`. A Stripe Link checkout is
created through `/api/v4/stripe-link`; nothing in the platform stores
raw card data — the payment types cannot hold PAN/CVV by construction,
and the TLS relay scrubs Luhn-valid card numbers from any inspection
path. Over-threshold or off-domain → an approval row you grant
explicitly.

## When things go wrong

- `/api/v1/diagnostics` reports each check honestly (storage reachability, browser path, crypto init).
- `/api/v4/executions/{id}/repair` and `/workflows/{id}/repair` re-bind parked executions after a deploy.
- Challenge solving (CAPTCHA/2FA prompts) is detected and surfaced via `/api/v1/sessions/{id}/challenge/solve` — never silently bypassed.
- Backup/restore CLI (M4-03) moves runs, workspaces, and IAM data between machines; see the admin guide.
