"""Startup assertions enforce the locked dependency tree (ADR-009)."""

from host_worker.version_check import LOCKED_VERSIONS, assert_locked_versions, run_self_check


def test_lock_constants_match_pyproject_pin():
    assert LOCKED_VERSIONS["browser-use"] == "1.0.12"
    assert LOCKED_VERSIONS["browser-harness"] == "0.1.16"
    assert LOCKED_VERSIONS["mcp"] == "2.3.0"
    assert LOCKED_VERSIONS["pillow"] == "13.0.0"
    assert LOCKED_VERSIONS["pydantic-ai-slim"] == "2.66.0"


def test_installed_versions_match_lock():
    observed = assert_locked_versions()  # raises VersionMismatchError on drift
    assert observed == LOCKED_VERSIONS


def test_self_check_reports_ok():
    report = run_self_check()
    assert report["status"] == "ok"
    assert report["protocol"] == "lbap.ipc.v1"
    assert report["telemetry"]["ANONYMIZED_TELEMETRY"] == "false"
    assert report["telemetry"]["browser_use_cloud_key_present"] is False
    assert report["versions"] == LOCKED_VERSIONS
