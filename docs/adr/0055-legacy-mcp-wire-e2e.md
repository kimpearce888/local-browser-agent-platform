# ADR-055: M6-04 — Wire-Level e2e for the Legacy 2025-11-25 MCP Era

- **Status:** Accepted (2026-12-08)
- **Task:** M6-04 — PSD §3.5 requires the Dual-Era MCP server
  ("2026-07-28 stateless server/discover + routing headers + MRTR +
  **2025-11-25 legacy handshake & SSE compatibility**"). The
  `2026-07-28` era has real wire e2e (mcp_e2e.rs: raw stateless POSTs,
  a real rmcp client, stdio); the legacy era had ONLY unit tests
  (`McpEra::Legacy2025.protocol_version()` and `negotiate`) — the
  actual wire behavior (sessions + SSE path through rmcp's
  `legacy_session_mode`) was never exercised against a real server.

## Context

The legacy path is delegated to rmcp's `legacy_session_mode = true`
(PSD FR-18 comment in mcp.rs): a `2025-11-25` client initializes with
`protocolVersion` in the request body, gets an `Mcp-Session-Id`, and
drives subsequent calls through that session. Nothing proved on the
wire that: the session header is issued and accepted, tool calls run
through the REAL control plane under a legacy session, and
session-less follow-ups are refused. A future rmcp upgrade could
silently break the legacy era with zero test failures.

## Decision

`mcp_e2e.rs` gains a native-HTTP (no rmcp client) legacy test that
behaves exactly like a 2025-11-25 client:

1. `initialize` with `protocolVersion: "2025-11-25"` in the BODY (no
   `MCP-Protocol-Version` header — that is the stateless-era signal);
   the response MUST carry `Mcp-Session-Id` and echo
   `protocolVersion: "2025-11-25"`.
2. `notifications/initialized` with the session header -> 2xx.
3. `tools/list` with the session -> the real tool registry
   (contains `lbap_create_run`).
4. `tools/call lbap_create_run` with the session -> the run is
   REALLY created (`structuredContent.status == "queued"`), recorded
   in the shared MRTR membership set.
5. The same `tools/list` WITHOUT the session header is refused
   (non-200) — sessions are not optional on the legacy path.
6. Body parsing tolerates BOTH JSON and SSE (`data:`-prefixed) POST
   responses, because rmcp may stream the reply; the assertions key
   on the JSON-RPC content, not the framing.

## Consequences

- Both PSD §3.5 eras now have wire-level proof against the same real
  server binary the CLI uses.
- rmcp upgrades that change legacy behavior will fail THIS test, not
  production clients.
- The stateless-era tests running in the same binary double as the
  coexistence regression: one server, two eras, both green.
