"""Independent post-run completion judge (PSD §3.1, PRD FR-06, M1-07).

When the operator selects a separate judge model, the worker passes
`judge=False` to browser-use's `Agent` (done in `agent_runner.py`) and
runs THIS judge instead: a separate LLM call after `Agent.run()`
returns, producing a structured verdict that is persisted independently
of the execution status (PSD §4: never collapse `run_status` and
`is_successful`).

The judge model is built from the same spec-JSON contract as the main
model (`LBAP_JUDGE_SPEC_JSON` → `model_factory.build_model`) and runs
locally — the verdict never leaves the machine.
"""

from __future__ import annotations

import json
from typing import Any

from pydantic import BaseModel, Field

from .model_factory import ModelSpecError, build_model

JUDGE_SPEC_ENV = "LBAP_JUDGE_SPEC_JSON"


class JudgeVerdict(BaseModel):
    """Structured judgement, stored verbatim next to the run record."""

    is_successful: bool | None = Field(
        description="true/false/uncertain (null) — independent of run_status"
    )
    is_done: bool = Field(description="whether the agent believes the goal was reached")
    reasons: list[str] = Field(default_factory=list)


class JudgeInput(BaseModel):
    goal: str
    final_result: str | None = None
    transcript_summary: str = ""


class JudgeUnavailableError(RuntimeError):
    """The judge call failed — surfaced as an uncertain verdict, never as success."""


def _judge_prompt(judge_input: JudgeInput) -> str:
    parts = [
        "You are the independent completion judge for a browser automation run.",
        "Decide ONLY from the evidence below whether the goal was completed.",
        "Be skeptical: claim success only when the evidence states it.",
        f"Goal:\n{judge_input.goal}",
    ]
    if judge_input.final_result is not None:
        parts.append(f"Agent's final result:\n{judge_input.final_result}")
    else:
        parts.append("The agent produced no final result.")
    if judge_input.transcript_summary:
        parts.append(f"Transcript summary:\n{judge_input.transcript_summary}")
    return "\n\n".join(parts)


async def judge_completion(
    judge_input: JudgeInput,
    judge_model: Any,
) -> JudgeVerdict:
    """Run one independent judge call with structured output.

    Any failure becomes an UNCERTAIN verdict (`is_successful=None`) with
    the failure recorded in `reasons` — a broken judge must never be
    counted as a success or a failure of the task itself.
    """
    try:
        from pydantic_ai import Agent  # noqa: PLC0415 — keeps judge imports lazy

        agent: Agent[None, JudgeVerdict] = Agent(
            judge_model,
            output_type=JudgeVerdict,
            instructions=(
                "Evaluate the run evidence and output a JudgeVerdict. "
                "Use is_successful=null when the evidence is insufficient."
            ),
        )
        result = await agent.run(_judge_prompt(judge_input))
        return result.output
    except Exception as exc:  # noqa: BLE001 — uncertainty is the honest fallback
        return JudgeVerdict(
            is_successful=None,
            is_done=False,
            reasons=[f"judge call failed: {exc}"],
        )


def judge_model_from_env(env: dict[str, str] | None = None) -> Any | None:
    """Build the judge model from `LBAP_JUDGE_SPEC_JSON` (None when unset)."""
    import os

    target = os.environ if env is None else env
    spec_json = target.get(JUDGE_SPEC_ENV)
    if not spec_json:
        return None
    try:
        return build_model(spec_json)
    except ModelSpecError as exc:
        raise JudgeUnavailableError(f"invalid {JUDGE_SPEC_ENV}: {exc}") from exc


def verdict_to_json(verdict: JudgeVerdict) -> str:
    """Canonical JSON for the IPC `judgement` field (PSD §4 field list)."""
    return json.dumps(verdict.model_dump(), ensure_ascii=False, sort_keys=True)
