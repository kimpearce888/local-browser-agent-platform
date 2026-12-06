# ADR-032: The Dual-Era MCP Server on rmcp — Discover Replaces Initialize (M2-08b)

**Status:** Accepted · **Date:** 2026-12-06 · **Milestone:** M2-08 (part 2 of 2)
**Follows:** ADR-031 (the `lbap` CLI — the tool surface IS the CLI dispatch)

## Context

PSD FR-18 requires a Dual-Era MCP server via `rmcp`: the `2026-07-28`
stateless core (`server/discover`, `Mcp-Method`/`Mcp-Name` routing
headers, MRTR) plus `2025-11-25` legacy handshake compatibility, over
stdio and authenticated Streamable HTTP. Research on the REAL SDK
(crates.io `rmcp 3.12.1`, sources read from the vendored registry)
showed the PSD anchors are the CURRENT spec, natively carried by rmcp:
`ServerHandler::discover`, SEP-2243 header validation inside the tower
service, SEP-2575 per-request `_meta` (protocolVersion +
clientCapabilities required on every stateless request), SEP-2567
(sessions removed on 2026-07-28 — always stateless), and SEP-2663/MRTR
task types in `model::mrtr`.

## Decision

### 1. One handler serves both eras through protocol negotiation

`LbapMcpServer::supported_protocol_versions()` advertises exactly
`[2026-07-28, 2025-11-25]`. rmcp routes 2026-07-28 requests statelessly
regardless of config; `StreamableHttpServerConfig.legacy_session_mode =
true` gives legacy clients sessions + SSE. `json_response = true`
prefers JSON for simple request/response calls. No separate legacy
implementation exists — one handler, two negotiation outcomes.

### 2. Tools are the CLI dispatch (zero drift)

23 tools (`lbap_diagnostics`, runs get/status/events/create/cancel/list,
sessions cost/queue/share, browsers list/action, skills CRUD, challenge
detect/report, `lbap_resume`, …) build `Command` enum variants and call
`mcp_cli::execute` on a `spawn_blocking` thread (the CLI client is
reqwest-blocking; never block the async runtime). Argument coercion
errors are `CliError::Usage` and come back as tool-level
`CallToolResult::error` with the honest `{"ok":false,"exit":1,...}` JSON
in both text and structured content. Unknown tool names are protocol
errors (`McpError`, `METHOD_NOT_FOUND`). Results are the raw
control-plane JSON — the MCP layer never re-shapes the truth.

### 3. MRTR = most-recently-used run, shared across stateless requests

Every tool call whose result carries a run id records an `MrtrEntry`
(capped ring of 16) into an `Arc<Mutex<Vec<_>>>` created once per HTTP
router and injected into every per-request server instance — the
Streamable HTTP factory builds a server per request, so per-instance
state would be invisible. `lbap_resume` is served from that state (not
the API): the newest entry lets a stateless client re-attach after a
crash. Full SEP-2663 `CreateTaskResult` materialization (async task
polling, `tasks/get`) stays deferred until a run runtime that can poll
exists; the MRTR intermediate-result model types remain available.

### 4. Transport: stdio for the local client, bearer-protected HTTP

`mcp-cli --stdio` serves the legacy handshake on stdin/stdout (same-user
trust). `mcp-cli --http <addr>` requires a bearer token
(`--token`/`LBAP_MCP_TOKEN` — refused to start without one, per FR-18
"authenticated Streamable HTTP"), refuses non-loopback binds
(loopback-only law), and mounts rmcp's `StreamableHttpService` under
`/mcp` behind an axum bearer middleware returning a JSON 401.

### 5. Tests prove BOTH eras with real clients

9 new e2e tests against a real api-server: raw stateless POSTs to `/mcp`
with SEP-2575 `_meta` + `MCP-Protocol-Version` header (discover asserts
both eras, ttlMs, serverInfo `_meta`; tools/call returns
`structuredContent.status = "queued"`); unknown tool → `-32601`; bearer
enforcement (401/401/200); a REAL rmcp client in
`ClientLifecycleMode::Discover` negotiating 2026-07-28, listing 23 tools,
creating a run, reading events, and resuming via MRTR; a legacy-mode
client verifying coercion failures are tool-level not panics; and a
process-level stdio e2e of the actual binary answering `initialize`
(2025-11-25) + `tools/list` + a real tool call on stdin/stdout.

## Key learnings (recorded in memory)

- `2026-07-28` has NO initialize handshake (`LATEST_WITH_INITIALIZE` is
  `2025-11-25`): an initialize client negotiating against our server
  correctly lands on 2025-11-25; the stateless era uses discover +
  per-request metadata.
- rmcp's Streamable HTTP rejects POSTs without
  `Accept: application/json, text/event-stream` (406).
- `StreamableHttpClientTransportConfig.auth_header` takes the RAW token
  (the transport adds the Bearer prefix); `allow_stateless = true` is
  required for a client to accept a sessionless 2026-07-28 server.
- `StreamableHttpServerConfig` is `#[non_exhaustive]`: mutate via
  `Default::default()` + field assignment.
- rmcp maps `McpError` onto a 4xx HTTP status; the protocol contract is
  the JSON-RPC body, so tests assert the error code there.

## References

- `crates/mcp-cli/src/mcp.rs` (registry, handler, router, bearer layer)
- `crates/mcp-cli/src/mcp_main.rs` (binary: `--stdio` / `--http`)
- `crates/mcp-cli/tests/mcp_e2e.rs`
