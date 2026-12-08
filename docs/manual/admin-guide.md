# LBAP Manual: Administrator Guide

Everything an operator needs to install, configure, back up, and
upgrade LBAP. Defaults are loopback-first; widening anything here widens
the attack surface too — the security guide (same directory) explains
what each surface means.

## Install

- **Debian/Ubuntu**: `dpkg -i lbap_<version>_amd64.deb` (built by
  `packaging/build-linux.sh`; the package is verified with the real
  `dpkg-deb` backend before it ships). Installs `lbap-api-server`,
  `lbap`, `mcp-cli` under `/usr/bin`, the Python host worker under
  `/usr/lib/lbap/host_worker`, and SBOM/notices under
  `/usr/share/doc/lbap`.
- **Self-host stack**: `docker compose -f packaging/compose.yaml up -d`
  brings up Postgres 16, MinIO (S3-compatible), the api-server, and the
  host worker with health-gated startup order. Override every
  `lbap-local-dev` credential in your own `.env`.
- **macOS / Windows**: `packaging/build-macos.sh` produces
  `lbap-macos.tar.gz`; `packaging/build-windows.ps1` produces
  `lbap-windows.zip`. Both stage the same binary set as the .deb.

## Configuration surface

Environment variables are the single configuration plane:

| Variable | Meaning |
|---|---|
| `LBAP_PG_URL` | Postgres DSN for durable runs/sessions/queues/IAM |
| `LBAP_S3_ENDPOINT`, `LBAP_S3_BUCKET`, `LBAP_S3_ACCESS_KEY`, `LBAP_S3_SECRET_KEY` | artifact store |
| `LBAP_MAX_AUTO_PAYMENT_CENTS` | payment threshold; absent = every payment needs a human |
| `LBAP_APPROVAL_ALLOW_DOMAINS` | comma-separated suffix-anchored allow list for navigate/form-submit AND payment targets |
| `LBAP_BIND` | api-server bind address (default loopback) |
| `LBAP_IAM_REQUIRED` | `1` enforces bearer-token auth on every non-public route (ADR-047); default OFF keeps the local UI/SDK behavior. The `/api/v1/iam/*` management surface is ALWAYS enforced (platform-admin tokens only) |
| `LBAP_HOST_WORKER_BIN` | python interpreter used to spawn the worker |

Fail-closed rules the operator should know: an empty allow list means
EVERY navigation and payment needs a human; `LBAP_MAX_AUTO_PAYMENT_CENTS=0`
keeps even one-cent payments behind a grant.

## Identity and access (M4-03 IAM / M5-01 REST auth)

- REST auth (ADR-047): start the server with `LBAP_IAM_REQUIRED=1`
  and every API call needs `Authorization: Bearer lbap_...`. Scopes
  are per-route-family (`runs:write`, `sessions:read`, ...); unknown
  routes fail closed. The management surface — create users
  (`POST /api/v1/iam/users`), mint tokens (`POST /api/v1/iam/tokens`),
  whoami (`GET /api/v1/iam/me`), audit verify
  (`GET /api/v1/iam/audit/verify`) — is ALWAYS enforced and needs a
  platform-admin token. Every authorize decision lands in the audit
  chain, refusals included.
- Bootstrap order on a fresh install: `lbap iam init --db <path>
  --admin-email <you>` (platform admin + one-time password), then
  mint a token (`lbap iam` CLI or `POST /api/v1/iam/tokens` with the
  admin bootstrap) before enabling `LBAP_IAM_REQUIRED=1` — otherwise
  you lock yourself out of your own server.

- Multi-user IAM with scoped tokens: issue per-user tokens with
  minimal scopes; tokens are capability-checked at the CDP gateway
  (an observer token literally cannot send a CDP method).
- OIDC with PKCE: configure your IdP issuer/client id; the client uses
  real PKCE (S256) — no implicit flow.
- Teams (`/api/v4/teams`) group users; roles gate the admin routes.
- Audit: a hash-chained audit log records every grant/refusal; the
  chain is tamper-evident (each entry commits the previous hash).
- Dual backends: the same IAM surface runs on rusqlite (single-host)
  and Postgres (cluster) with parity tests — your choice of storage
  does not change behavior.

## Backup and restore

The backup/restore CLI (see `--help` on `lbap`) snapshots runs,
workspaces, queues, and IAM rows, with verified restore into a fresh
store. M4-06's release gate exercises install → backup → wipe →
restore → uninstall on a clean environment; keep the generated archive
in the artifact store (it is content-addressed like every other
artifact).

## Upgrades

Versions are additive; storage migrations run on boot. Parked
workflow executions survive upgrades — after a deploy, run
`POST /api/v4/workflows/{id}/repair` or
`/api/v4/executions/{id}/repair` to re-bind gates whose policy digest
changed (the digest BINDS the policy, so a tightened payment rule
re-gates in-flight payments instead of riding stale grants).

## Chromium management

The supervisor pins `Chromium for Testing` downloads with verified
SHA-256 or uses your own Chrome/Chromium binary. Process trees are
owned via process groups (Linux) / Job Objects (Windows). On Ubuntu
24.04 with `apparmor_restrict_unprivileged_userns=1`, the platform
DETECTS the restriction honestly and prefers the rootless-container
route — it never silently downgrades to trusted-host mode.

## SBOM and supply chain

Every release artifact carries `sbom.cdx.json` (CycloneDX 1.5) and
`sbom.spdx.json` (SPDX 2.3) generated from the resolved cargo graph,
plus `THIRD_PARTY_NOTICES.md`. All three are generated by
`packaging/gen_sbom.py` / `gen_notices.py` — never hand-edited; the
test suite proves they match Cargo.lock exactly.
