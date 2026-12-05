"""M1-07d judge pipeline tests (pydantic-ai TestModel — no network)."""

import asyncio
import json

import pytest
from pydantic_ai.models.test import TestModel

from host_worker.judge import (
    JudgeInput,
    JudgeUnavailableError,
    JudgeVerdict,
    judge_completion,
    judge_model_from_env,
    verdict_to_json,
)


def test_successful_run_judged_with_structured_output(monkeypatch):
    judge_model = TestModel(
        call_tools=[],
        custom_output_args=json.dumps(
            {"is_successful": True, "is_done": True, "reasons": ["final result states success"]}
        ),
    )
    # Capture the prompt actually sent to the judge model.
    import host_worker.judge as judge_mod

    prompts: list[str] = []
    original = judge_mod._judge_prompt
    monkeypatch.setattr(
        judge_mod,
        "_judge_prompt",
        lambda judge_input: prompts.append(original(judge_input)) and prompts[-1],
    )
    verdict = asyncio.run(
        judge_completion(
            JudgeInput(goal="buy milk", final_result="Bought 2 liters of milk."),
            judge_model,
        )
    )
    assert verdict.is_successful is True
    assert verdict.is_done is True
    # The judge really saw the goal and the final result.
    assert prompts and "buy milk" in prompts[0]
    assert "Bought 2 liters of milk." in prompts[0]


def test_judge_failure_is_uncertain_never_success():
    class BrokenModel:
        pass  # pydantic-ai cannot build anything from this

    verdict = asyncio.run(
        judge_completion(JudgeInput(goal="buy milk", final_result="done"), BrokenModel())
    )
    assert verdict.is_successful is None, "a broken judge must not fake certainty"
    assert verdict.is_done is False
    assert verdict.reasons and "judge call failed" in verdict.reasons[0]


def test_missing_final_result_is_visible_to_the_judge(monkeypatch):
    judge_model = TestModel(
        call_tools=[],
        custom_output_args=json.dumps({"is_successful": None, "is_done": False, "reasons": []}),
    )
    import host_worker.judge as judge_mod

    prompts: list[str] = []
    original = judge_mod._judge_prompt
    monkeypatch.setattr(
        judge_mod,
        "_judge_prompt",
        lambda judge_input: prompts.append(original(judge_input)) and prompts[-1],
    )
    verdict = asyncio.run(judge_completion(JudgeInput(goal="g"), judge_model))
    assert verdict.is_successful is None
    assert prompts and "produced no final result" in prompts[0]


def test_verdict_json_is_stable_and_sorted():
    rendered = verdict_to_json(JudgeVerdict(is_successful=True, is_done=True, reasons=["r"]))
    assert json.loads(rendered) == {
        "is_successful": True,
        "is_done": True,
        "reasons": ["r"],
    }


def test_judge_model_from_env_builds_or_raises():
    spec = (
        '{"provider":"ollama","base_url":"http://127.0.0.1:11434",'
        '"model":"judge-model","dialect":"openai"}'
    )
    model = judge_model_from_env({"LBAP_JUDGE_SPEC_JSON": spec})
    assert model is not None
    assert model.model_name == "judge-model"
    with pytest.raises(JudgeUnavailableError):
        judge_model_from_env({"LBAP_JUDGE_SPEC_JSON": '{"model": "no-base-url"}'})
    assert judge_model_from_env({}) is None
