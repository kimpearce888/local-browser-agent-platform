"""Startup version assertions against the locked dependency tree (PSD §3.1
step 2: assert exact installed versions against `python/uv.lock`).

Fail-fast beats a half-initialized worker discovering drift mid-run.
"""

from __future__ import annotations

from importlib import metadata

from .clamp import BROWSER_USE_DEFAULT_MAX_CONTEXT_CHARS  # noqa: F401  (re-export convenience)
from .ipc import PROTOCOL_NAME  # noqa: F401
from .telemetry import CloudKeyPresentError, disable_telemetry, ensure_cloud_key_absent  # noqa: F401

# ADR-009: exact upstream pins of browser-use 1.0.9 (uv.lock enforces the
# full tree; this subset is asserted at every worker start).
LOCKED_VERSIONS: dict[str, str] = {
    "browser-use": "1.0.9",
    "browser-harness": "0.1.13",
    "mcp": "2.3.0",
    "pillow": "12.3.0",
    "pydantic-ai-slim": "2.66.0",
}


class VersionMismatchError(RuntimeError):
    """Raised when an installed package drifts from the locked version."""


def installed_version(distribution: str) -> str:
    return metadata.version(distribution)


def assert_locked_versions() -> dict[str, str]:
    """Assert every locked package version; return the observed map."""
    observed: dict[str, str] = {}
    for dist, expected in LOCKED_VERSIONS.items():
        try:
            found = installed_version(dist)
        except metadata.PackageNotFoundError as exc:
            raise VersionMismatchError(
                f"{dist} is not installed but the lock pins {expected}"
            ) from exc
        if found != expected:
            raise VersionMismatchError(
                f"{dist}: locked {expected}, installed {found}"
            )
        observed[dist] = found
    return observed


def run_self_check() -> dict[str, object]:
    """Full pre-flight used by `python -m host_worker --self-check` and tests:
    telemetry off, cloud key absent, versions locked."""
    telemetry_snapshot = disable_telemetry()
    ensure_cloud_key_absent()
    versions = assert_locked_versions()
    return {
        "status": "ok",
        "protocol": PROTOCOL_NAME,
        "worker_version": __import__("host_worker").__version__,
        "telemetry": telemetry_snapshot,
        "versions": versions,
        "stock_max_context_chars": BROWSER_USE_DEFAULT_MAX_CONTEXT_CHARS,
    }
