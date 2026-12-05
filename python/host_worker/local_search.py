"""LBAP's local search tool for browser-use `Tools` (PSD §3.1: keep
`web_search=False` and register LBAP's local search tool).

The backend is pluggable and defaults to an honest "unavailable" backend:
the tool EXISTS and answers with a structured message instead of silently
doing nothing or phoning home (Split-Plane Egress Proxy would block it
anyway). A real local backend (e.g. a SearxNG instance reachable only over
the split plane) is plugged in by configuring `set_backend` at worker start.
"""

from __future__ import annotations

import json
from collections.abc import Callable
from typing import Any

Backend = Callable[[str], dict[str, Any]]

_backend: Backend | None = None


class SearchUnavailableError(RuntimeError):
    """Raised when no local search backend is configured."""


def set_backend(backend: Backend | None) -> None:
    """Install (or clear) the process-wide local search backend."""
    global _backend
    _backend = backend


def run_local_search(query: str) -> dict[str, Any]:
    """Execute the configured backend; unavailable = honest structured answer."""
    if _backend is None:
        return {
            "status": "unavailable",
            "reason": "no local search backend is configured in this worker",
            "query": query,
        }
    return _backend(query)


def local_search_action(tools: Any) -> None:
    """Register the LBAP local search action on a browser-use `Tools`."""

    @tools.action("LBAP local web search: look up current information for a query")
    def lbap_local_search(query: str) -> str:
        try:
            result = run_local_search(query)
        except Exception as exc:  # noqa: BLE001 — the agent needs a string, not a crash
            result = {"status": "error", "reason": str(exc), "query": query}
        return json.dumps(result, ensure_ascii=False)

    return None
