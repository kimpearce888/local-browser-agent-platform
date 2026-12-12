"""Supervisor-provided browser options passthrough (PSD §3.3, M1-08).

PSD §4 law: the Python worker NEVER sees profile directory paths (or the
Chromium executable) — it attaches to the supervisor-owned Chromium over
CDP. `LBAP_SESSION_BROWSER_JSON` therefore carries ONLY allowlisted,
path-free options that browser-use 1.0.12's `Browser(...)` accepts as
constructor kwargs:

    allowed_domains: list[str]
    prohibited_domains: list[str]
    block_ip_addresses: bool

`keep_alive` is deliberately NOT passthrough here: it already has its
own channel (`LBAP_WORKER_KEEP_ALIVE`), and two channels for one knob
collide at `Browser(...)` construction — duplicates are a bug farm.

Anything else — especially `user_data_dir`, `executable_path`, `local` —
is a LOUD startup error, never silently dropped: a path leaking through
this channel would break the split sandbox invariant.
"""

from __future__ import annotations

import json
from typing import Any

BROWSER_OPTIONS_ENV = "LBAP_SESSION_BROWSER_JSON"

ALLOWED_BROWSER_OPTION_KEYS: frozenset[str] = frozenset(
    {
        "allowed_domains",
        "prohibited_domains",
        "block_ip_addresses",
    }
)

# Keys that would smuggle a filesystem path or process-local control into
# the worker; rejected explicitly with their names in the error.
FORBIDDEN_BROWSER_OPTION_KEYS: frozenset[str] = frozenset(
    {
        "user_data_dir",
        "executable_path",
        "local",
        "cdp_url",  # owned by LBAP_SESSION_CDP_URL, not this channel
        "keep_alive",  # owned by LBAP_WORKER_KEEP_ALIVE, not this channel
        "kind",
        "use_cloud",
    }
)


class BrowserOptionsError(ValueError):
    """Raised when LBAP_SESSION_BROWSER_JSON violates the allowlist."""


def browser_options_from_env(env: dict[str, str] | None = None) -> dict[str, Any]:
    """Parse and validate the supervisor's browser options JSON.

    Returns kwargs ready for `Browser(...)`. Absent/empty env → {}.

    Raises:
        BrowserOptionsError: on invalid JSON, unknown/forbidden keys, or
            values with the wrong shape.
    """
    import os

    target = os.environ if env is None else env
    raw = target.get(BROWSER_OPTIONS_ENV, "")
    if not raw.strip():
        return {}
    try:
        data = json.loads(raw)
    except json.JSONDecodeError as exc:
        raise BrowserOptionsError(f"{BROWSER_OPTIONS_ENV} is not valid JSON: {exc}") from exc
    if not isinstance(data, dict):
        raise BrowserOptionsError(f"{BROWSER_OPTIONS_ENV} must be a JSON object")

    options: dict[str, Any] = {}
    for key, value in data.items():
        if key in FORBIDDEN_BROWSER_OPTION_KEYS:
            raise BrowserOptionsError(
                f"{BROWSER_OPTIONS_ENV}: {key!r} is never worker-visible "
                "(PSD §4: profile paths and executables stay Rust-side)"
            )
        if key not in ALLOWED_BROWSER_OPTION_KEYS:
            raise BrowserOptionsError(
                f"{BROWSER_OPTIONS_ENV}: unknown option {key!r} "
                f"(allowed: {sorted(ALLOWED_BROWSER_OPTION_KEYS)})"
            )
        if key in ("allowed_domains", "prohibited_domains"):
            if not isinstance(value, list) or not all(isinstance(item, str) for item in value):
                raise BrowserOptionsError(f"{BROWSER_OPTIONS_ENV}: {key} must be a list of strings")
        elif not isinstance(value, bool):
            raise BrowserOptionsError(f"{BROWSER_OPTIONS_ENV}: {key} must be a boolean")
        options[key] = value
    return options
