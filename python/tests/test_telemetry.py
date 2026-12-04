"""Tests for the telemetry kill-switch and cloud-key guard."""

import pytest

from host_worker.telemetry import (
    ANONYMIZED_TELEMETRY_KEY,
    CLOUD_API_KEY_ENV,
    CloudKeyPresentError,
    disable_telemetry,
    ensure_cloud_key_absent,
)


def test_disable_telemetry_sets_env_before_import_time():
    env: dict[str, str] = {}
    snapshot = disable_telemetry(env)
    assert env[ANONYMIZED_TELEMETRY_KEY] == "false"
    assert snapshot[ANONYMIZED_TELEMETRY_KEY] == "false"
    assert snapshot["browser_use_cloud_key_present"] is False


def test_disable_telemetry_is_idempotent_and_overrides_enabled_state():
    env = {ANONYMIZED_TELEMETRY_KEY: "true"}
    disable_telemetry(env)
    disable_telemetry(env)
    assert env[ANONYMIZED_TELEMETRY_KEY] == "false"


def test_real_os_environment_is_switched_off():
    import os

    disable_telemetry()  # run against the real os.environ
    assert os.environ[ANONYMIZED_TELEMETRY_KEY] == "false"


def test_cloud_key_absent_by_default():
    ensure_cloud_key_absent({})


def test_cloud_key_presence_fails_fast():
    with pytest.raises(CloudKeyPresentError):
        ensure_cloud_key_absent({CLOUD_API_KEY_ENV: "sk-browser-use-cloud-key"})
    # Blank values are treated as absent.
    ensure_cloud_key_absent({CLOUD_API_KEY_ENV: "   "})


def test_real_worker_env_has_no_cloud_key():
    ensure_cloud_key_absent()  # real os.environ — must not raise in CI
