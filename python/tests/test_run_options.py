"""M13-03 (D10/D11): per-run run-option surfaces.

D10 — `LBAP_USE_VISION` override: the composer's per-run Vision choice
must beat the model-spec `vision` flag; absent → the spec keeps its
existing authority.
D11 — `LBAP_ATTACHED_FILES_JSON`: the resolved workspace-relative
attachment paths the worker announces as an `attachments` event and
annotates into the first turn's prompt.
"""

from __future__ import annotations

import json

import pytest

from host_worker.agent_runner import annotate_task_with_attachments
from host_worker.worker import _attached_files_from_env, _env_wants_vision, _resolve_use_vision

VISION_SPEC = json.dumps({"model": "m", "base_url": "http://x", "vision": True})
PLAIN_SPEC = json.dumps({"model": "m", "base_url": "http://x"})


def test_spec_vision_flag_keeps_authority_without_override(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("LBAP_USE_VISION", raising=False)
    assert _env_wants_vision(VISION_SPEC) is True
    assert _resolve_use_vision(VISION_SPEC) is True
    assert _resolve_use_vision(PLAIN_SPEC) is False


def test_per_run_vision_override_wins(monkeypatch: pytest.MonkeyPatch) -> None:
    # Off overrides a vision-capable spec; on upgrades a text-only one.
    monkeypatch.setenv("LBAP_USE_VISION", "0")
    assert _resolve_use_vision(VISION_SPEC) is False
    monkeypatch.setenv("LBAP_USE_VISION", "1")
    assert _resolve_use_vision(PLAIN_SPEC) is True
    monkeypatch.setenv("LBAP_USE_VISION", "false")
    assert _resolve_use_vision(VISION_SPEC) is False
    monkeypatch.setenv("LBAP_USE_VISION", "TRUE")
    assert _resolve_use_vision(PLAIN_SPEC) is True


def test_attached_files_env_parsing(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("LBAP_ATTACHED_FILES_JSON", raising=False)
    assert _attached_files_from_env() == []
    monkeypatch.setenv("LBAP_ATTACHED_FILES_JSON", "not json")
    assert _attached_files_from_env() == []
    monkeypatch.setenv("LBAP_ATTACHED_FILES_JSON", json.dumps(["outputs/x.html", "data.csv"]))
    assert _attached_files_from_env() == ["outputs/x.html", "data.csv"]
    monkeypatch.setenv("LBAP_ATTACHED_FILES_JSON", json.dumps({"a": 1}))
    assert _attached_files_from_env() == []


def test_annotate_task_with_attachments_shape() -> None:
    annotated = annotate_task_with_attachments(
        "Fill the demo form", ["outputs/registration-check.html", "data.csv"]
    )
    assert annotated.startswith(
        "Fill the demo form\n\nAttached files available in the workspace:\n"
    )
    assert "- outputs/registration-check.html" in annotated
    assert "- data.csv" in annotated
    # No attachments → the task passes through untouched.
    assert annotate_task_with_attachments("unchanged", []) == "unchanged"
