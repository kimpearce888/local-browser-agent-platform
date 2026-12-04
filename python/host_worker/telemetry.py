"""Telemetry kill-switch (must run BEFORE `import browser_use`).

PITFALL #9: `ANONYMIZED_TELEMETRY=false` only silences usage analytics —
`browser_use.feedback()` still phones home, which the Split-Plane Egress
Proxy blocks at the network layer (policy-security crate). The worker's
layer of defense is to make the environment hostile to telemetry before any
upstream import, and to keep cloud credentials unset by default.
"""

from __future__ import annotations

import os
from collections.abc import MutableMapping

TELEMETRY_OFF = "false"
ANONYMIZED_TELEMETRY_KEY = "ANONYMIZED_TELEMETRY"
CLOUD_API_KEY_ENV = "BROWSER_USE_API_KEY"


class CloudKeyPresentError(RuntimeError):
    """Raised when a Browser Use Cloud key is present in the worker env."""


def disable_telemetry(env: MutableMapping[str, str] | None = None) -> dict[str, str]:
    """Force telemetry off and return a snapshot for the supervisor log.

    Idempotent; safe to call repeatedly and from tests with a fake mapping.
    """
    target = os.environ if env is None else env
    target[ANONYMIZED_TELEMETRY_KEY] = TELEMETRY_OFF
    snapshot = {
        ANONYMIZED_TELEMETRY_KEY: target[ANONYMIZED_TELEMETRY_KEY],
        "browser_use_cloud_key_present": CLOUD_API_KEY_ENV in target,
    }
    return snapshot


def ensure_cloud_key_absent(env: MutableMapping[str, str] | None = None) -> None:
    """Fail fast if a Browser Use Cloud API key leaked into the worker env.

    The worker is a local-LLM-first process; BYOK remote providers are
    configured explicitly by the user through the Control Plane and injected
    only into the inference client config — never into the default worker
    environment.
    """
    target = os.environ if env is None else env
    if CLOUD_API_KEY_ENV in target and target[CLOUD_API_KEY_ENV].strip():
        raise CloudKeyPresentError(
            f"{CLOUD_API_KEY_ENV} must be unset in the host worker environment; "
            "remote BYOK providers are opt-in via provider configuration"
        )
