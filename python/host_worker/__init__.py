"""LBAP v5.0 Python host worker.

Runs under Rust supervision over the `lbap.ipc.v1` Unix socket and connects
to Chromium ONLY via an authenticated `Browser(cdp_url=...)` (ADR-002).
Telemetry is killed before `browser_use` is ever imported (ADR/invariant 7).
"""

__version__ = "0.1.0"
