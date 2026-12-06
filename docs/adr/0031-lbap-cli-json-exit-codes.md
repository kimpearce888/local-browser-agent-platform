# ADR-031: The `lbap` CLI — One JSON Document, Stable Exit Codes (M2-08a)

**Status:** Accepted · **Date:** 2026-12-06 · **Milestone:** M2-08 (part 1 of 2)
**Complements:** ADR-022 (stores), ADR-023 (v4 facade), ADR-025 (honesty rule), ADR-027/028/029/030 (local-only surfaces)
**Follows:** M2-08b will cover the `rmcp` dual-era MCP server in the same crate.

## Context

The TODO requires a "full `lbap` CLI (JSON output, stable exit codes, all
resource command groups)". The control plane already speaks HTTP on
`127.0.0.1:8674` (`LBAP_API_PORT`, `api_server::serve`), and the route
inventory was verified line-by-line before any CLI mapping was written:
the v4 facade (runs incl. status/cancel/attachments, sessions incl.
cost/cost-cap/compact/purge/queue/share, browsers incl. action/
downloads/proxy, workspaces incl. size/files, profiles, extensions,
network-policies, integrations incl. categories/status, feedback,
stripe-link), the v1 read model (runs detail/events, sessions, browsers,
profiles, models, agents, diagnostics), the ADR-029 challenge group, and
the ADR-030 skills registry.

## Decision

### 1. One JSON document, always, on stdout

Success prints the API's response verbatim — the CLI never re-shapes the
truth. Every failure prints `{"ok": false, "exit": <code>, "error": ...}`
on STDOUT (not stderr), so pipelines can parse the failure too. Usage
failures from clap itself are caught via `try_parse_from` and printed the
same way (`--help`/`--version` remain clap-rendered).

### 2. Stable exit codes

`0` ok · `1` usage (bad flag payload, unreadable file, unknown command) ·
`2` transport (server down/unreachable/timeout) · `3` API error (HTTP
>= 400, body carried verbatim) · `4` non-JSON response (never silently
swallowed). Transport is distinct from API error because "the platform is
down" and "the platform refused this" need different handling in scripts.

### 3. Command groups mirror the VERIFIED routes only

runs, sessions, browsers, workspaces, profiles, extensions, policies,
integrations, skills, challenges, info, feedback, stripe-link, plus
`lbap api METHOD PATH [--json BODY]` as the raw passthrough for the long
tail. Nothing is mapped to a route that was not seen in the router
source; the browser action subcommand sends `{"action": stop|pause|resume}`
(PATCH, per v4b) and share-set takes `--active true|false` as a STRING
(clap bool flags parse no value — `--active false` would otherwise be a
usage error the operator cannot see past).

### 4. The CLI is a library + a thin binary

`mcp-cli` gained a `[lib]` target: `mcp_cli::run(args) -> i32` and
`mcp_cli::execute(client, command)` are the dispatch path the binary
prints from, so integration tests drive the exact same code. Tests run
against a REAL api-server: `api_server::spawn_serve` (new public seam)
binds `127.0.0.1:0`, serves the full control-plane router in the
background, and returns the bound address immediately; a tempdir data
root via `LBAP_DATA_DIR`. Three test layers: library dispatch over HTTP
(11 tests, all groups + failure modes), process-level e2e of the actual
binary (3 tests: stdout-is-one-JSON, process exit codes), and the moved
unit tests (4). `serve()` now returns the bound address at completion
for the binary's ready log.

## Consequences

- The skills group (`skills put --skill-md FILE --helpers FILE`) makes
  ADR-030's registry operable end-to-end: PUT → list → get → delete and
  the real python syntax rejection are all driven through HTTP in tests.
- The runs flow (create → idempotent re-create → get → status → events →
  attachments → list → cancel) and the share flow (create → shareUrl
  shape → revoke) are proven against durable rows on a real server.
- Honest nulls are asserted, not guessed: `challenges get` on an unknown
  session returns exit 0 with a null report (ADR-029's "null when never"),
  while detect/handoff/resolve/solve on the same id are exit 3 (404).
- M2-08b (`rmcp` MCP server) lands in this crate next; the era constants
  (`2026-07-28`, `2025-11-25`) were already fixed and unit-tested here.

## References

- `crates/mcp-cli/src/lib.rs` (CLI library), `src/main.rs` (thin binary)
- `crates/mcp-cli/tests/cli_http.rs`, `tests/cli_binary.rs`
- `crates/api-server/src/lib.rs` (`spawn_serve` seam, `serve` addr return)
