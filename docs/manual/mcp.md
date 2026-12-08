# LBAP Manual: MCP Integration

LBAP exposes the platform as Model Context Protocol (MCP) tools so any
MCP-capable agent host (Claude Desktop, IDE assistants, custom hosts)
can drive real browsers without giving that host a raw HTTP client.
The MCP server is the `mcp-cli` binary (`mcp-cli serve` speaks the MCP
JSON-RPC protocol over stdio; `lbap` remains the human-facing CLI).

## Tool surface

The shipped tool set (names are stable; schemas are introspectable via
MCP `tools/list`):

- **Observability**: `lbap_diagnostics`, `lbap_models`,
  `lbap_list_runs`, `lbap_get_run`, `lbap_run_status`,
  `lbap_run_events`, `lbap_list_sessions`, `lbap_get_session`,
  `lbap_session_cost`, `lbap_list_browsers`.
- **Action**: `lbap_create_run` (task, model, optional
  idempotencyKey/sessionId/workspaceId/skills), `lbap_cancel_run`,
  `lbap_queue_append`, `lbap_browser_action`.
- **Sharing**: `lbap_share_create`, `lbap_share_set` — session share
  links with read-only viewers.
- **Skills**: `lbap_list_skills`, `lbap_get_skill`, `lbap_put_skill`,
  `lbap_delete_skill` — skill packs are versioned content addressed
  like every other artifact.

## The security model you are plugging into

MCP tools map onto the SAME capability surface as the HTTP API — no
elevated bypass exists. What the MCP host can do is exactly what its
token's scopes allow: approvals still gate payments, the control lease
still locks the viewport while the agent drives, and the observer can
watch but never steer. An MCP client that asks for something the
policy refuses receives the SAME machine-readable reason list the API
returns — audit and tool output stay identical.

## Wiring an MCP host

Register the server once:

```json
{
  "mcpServers": {
    "lbap": {
      "command": "/usr/local/bin/mcp-cli",
      "args": ["serve"],
      "env": { "LBAP_API_URL": "http://127.0.0.1:8080" }
    }
  }
}
```

`mcp-cli` talks to the api-server at `LBAP_API_URL` (default
`http://127.0.0.1:8080`); credentials, if any, travel with the server
process environment — never inside tool arguments, so prompts and
logs stay free of secret material.

## Idempotency and events

`lbap_create_run` accepts an `idempotencyKey`: retried tool calls with
the same key return the SAME run instead of duplicating work — this is
the same guarantee the HTTP layer gives browser-use SDK clients
(M2-01). Long-running work is followed through `lbap_run_events`,
which streams the persisted event log (handoff checkpoints included),
so an MCP agent can resume its own narrative after a restart instead
of re-deriving what happened.

## Where MCP ends

The MCP surface deliberately EXPOSES no admin routes (user/token
administration, OIDC setup, backup/restore). Those live in the
admin guide's HTTP/CLI surface behind operator credentials — an agent
host asking for them is out of scope by design.
