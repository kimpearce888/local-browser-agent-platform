---
name: cloud-v4-api-and-mcp-parity
description: Implement faithful /api/v1 + Cloud V4 /api/v4 compatibility verified against the vendored OpenAPI schema and browser-use-sdk, plus dual-era MCP server via rmcp.
---

# Skill: Cloud V4 API & Dual-Era MCP Parity

1. **OpenAPI Provenance:** Commit `docs/reference/browser-use-cloud-v4.openapi.json` once in M0 with UTC timestamp + SHA-256 in `docs/reference/browser-use-cloud-v4.provenance.md`. Never fetch at runtime.
2. **Cloud V4 Facade (`/api/v4`):** Back with `core-domain` services; accept local scoped keys via `X-Browser-Use-API-Key`; preserve soft-delete vs purge; absorb `POST /api/v4/feedback` locally; test directly with Python `browser-use-sdk`.
3. **Dual-Era MCP (`rmcp`):** Support stdio and authenticated Streamable HTTP across `2026-07-28` stateless core (`server/discover`, `Mcp-Method`/`Mcp-Name`, MRTR) and `2025-11-25` legacy handshake/SSE compatibility, pairing MRTR with async polling tools.
