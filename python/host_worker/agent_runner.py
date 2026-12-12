"""Browser-use execution layer for the host worker (PSD §3.1, M1-05).

Guarantees enforced here (ADR-015):
- telemetry is hostile before `browser_use` is ever imported;
- exactly ONE `Browser` per session, constructed with the supervisor's
  `cdp_url` and `keep_alive` (one-Agent-one-Browser);
- exactly ONE `Agent` per session: later turns go through the sync
  `add_new_task()` (browser-use 1.0.12 continues the conversation on the
  next `run()`), serialized by a lock — never concurrent turns;
- `web_search=False` and LBAP's local search tool registered in `Tools`;
- `max_context_chars` is the Rust-agreed clamp (`int(ctx_tokens * 3.0 *
  0.72)`, see `clamp.py`);
- `judge` follows the independent-judge configuration (PSD §3.1);
- `use_vision` follows the discovery engine's `vision` flag (M1-07:
  Text-Only DOM Mode for non-VLM local models);
- Browser construction carries ONLY allowlisted, path-free supervisor
  options (M1-08) — profile directories never reach Python (PSD §4);
- NO `timeout=` is passed to `Agent.run()` — the Rust supervisor owns the
  active execution timer (it suspends while awaiting_human).
"""

from __future__ import annotations

import asyncio
import contextlib
import inspect
import json
from collections.abc import Awaitable, Callable
from dataclasses import dataclass, field
from typing import Any, Protocol

from .clamp import max_context_chars as clamp_max_context_chars
from .local_search import local_search_action

EVENT_TURN_STARTED = "turn_started"
EVENT_TURN_FINISHED = "turn_finished"
# M13-03 (D11): the caller-attached files for this run (workspace-relative).
EVENT_ATTACHMENTS = "attachments"

# M7-02: the independent judge's verdict event (persisted via run_event,
# mirroring the browser-use turn events' envelope).
EVENT_JUDGE_VERDICT = "judge_verdict"

# M10-03: the in-run human handoff. `requested` moves the run into the
# state machine's `awaiting_human` (the browser reaper PAUSES on that
# state); `resumed` returns it to `running` before the terminal verdict.
EVENT_HUMAN_HANDOFF_REQUESTED = "human_handoff_requested"
EVENT_HUMAN_HANDOFF_RESUMED = "human_handoff_resumed"


class RunnerEnvironmentError(RuntimeError):
    """The worker environment is not hostile enough to import browser_use."""


def assert_telemetry_hostile(env: dict[str, str] | None = None) -> None:
    """Refuse to import browser_use unless the kill-switch is already set.

    The import happens lazily INSIDE the runner; this gate runs first and
    reads the same env the real process would use.
    """
    import os

    target = os.environ if env is None else env
    if target.get("ANONYMIZED_TELEMETRY", "").lower() != "false":
        raise RunnerEnvironmentError(
            "ANONYMIZED_TELEMETRY must be 'false' before browser_use is imported "
            "(host_worker.telemetry.disable_telemetry)"
        )


def load_browser_use() -> Any:
    """Import browser_use lazily, only after the environment gate passes."""
    assert_telemetry_hostile()
    import browser_use  # noqa: PLC0415 (deliberate late import)

    return browser_use


@dataclass
class TurnOutcome:
    status: str  # "completed" | "failed"
    final_result: str | None = None
    usage: dict[str, Any] = field(default_factory=dict)
    # M7-02: the INDEPENDENT judge's verdict JSON (PSD §4 `judgement`
    # field), persisted verbatim next to the run record over IPC.
    judgement: str | None = None


@dataclass
class RunnerConfig:
    cdp_url: str
    keep_alive: bool = True
    max_context_chars: int | None = None
    independent_judge: bool = False
    max_steps: int = 100
    # Text-Only DOM Mode (PRD FR-06): False → Agent(use_vision=False) —
    # no screenshot reaches the model (non-VLM local models, privacy).
    use_vision: bool = False
    # Supervisor-provided, allowlisted Browser kwargs (M1-08) — never
    # contains profile paths (PSD §4; enforced by browser_options).
    browser_options: dict[str, Any] = field(default_factory=dict)
    # M2-09 (ADR-030): Browser Use skills (SKILL.md + agent_helpers.py)
    # — a directory root plus the skill names selected for this run.
    # Both must be set together; a name without a root is a config error.
    skills_dir: str | None = None
    skills: list[str] = field(default_factory=list)
    # M10-03: the requested structured output (a simple JSON Schema
    # object subset) — becomes the Agent's output_model_schema; the
    # schema-validated JSON lands in the run's final_result.
    output_schema: dict[str, Any] | None = None
    # M13-03 (D11): workspace-relative paths of the files the caller
    # attached to this run (validated by the control plane). Surfaced to
    # the agent on the first turn and emitted as an `attachments` event
    # so the UI/CLI see exactly what the run received.
    attached_files: list[str] = field(default_factory=list)


class LlmFactory(Protocol):
    def __call__(self) -> Any: ...


Emit = Callable[[dict[str, Any]], Awaitable[int]]

_SCHEMA_TYPE_MAP: dict[str, type] = {
    "string": str,
    "number": float,
    "integer": int,
    "boolean": bool,
    "array": list,
    "object": dict,
}


def output_model_from_schema(schema: dict[str, Any]) -> type[Any]:
    """M10-03: a simple JSON-Schema object subset → a dynamic pydantic
    model for browser-use's `output_model_schema`.

    Supported: top-level object with `properties` of scalar/array/object
    types and a `required` list. Anything beyond is a REFUSAL naming the
    unsupported shape — never a silently weakened schema.
    """
    import pydantic

    if schema.get("type") != "object":
        raise ValueError(f'outputSchema must be {{"type":"object"}}, got {schema.get("type")!r}')
    fields: dict[str, Any] = {}
    required = set(schema.get("required", []))
    for name, spec in schema.get("properties", {}).items():
        kind = spec.get("type", "string")
        py_type = _SCHEMA_TYPE_MAP.get(kind)
        if py_type is None:
            raise ValueError(f"outputSchema property {name!r}: unsupported type {kind!r}")
        fields[name] = (
            py_type,
            ... if name in required else None,
        )
    if not fields:
        raise ValueError("outputSchema must declare at least one property")
    return pydantic.create_model("RunOutput", **fields)


class AgentRunner:
    """One session's browser-use execution layer.

    `llm_factory` is injectable: the real worker builds a pydantic-ai model
    from the supervisor's env config; tests inject a duck-typed fake.
    `browser_use_module` is injectable for the same reason (default: the
    gated lazy import of the pinned 1.0.9).
    """

    def __init__(
        self,
        config: RunnerConfig,
        llm_factory: LlmFactory,
        browser_use_module: Any | None = None,
    ) -> None:
        self._config = config
        self._llm_factory = llm_factory
        self._bu = browser_use_module
        self._browser: Any | None = None
        self._agent: Any | None = None
        self._tools: Any | None = None
        self._llm: Any | None = None
        self._turn_lock = asyncio.Lock()
        self._turn_in_flight = False
        # M10-03: the handoff bridge — the emit hook + its loop for the
        # current turn (the tool is sync; the emit is fire-and-forget
        # scheduled on the turn's loop, so ordering is preserved), and
        # whether THIS turn requested a handoff (resume at turn end).
        self._emit: Emit | None = None
        self._emit_loop: asyncio.AbstractEventLoop | None = None
        self._handoff_in_turn = False

    # ---- session singletons --------------------------------------------------

    def _module(self) -> Any:
        if self._bu is None:
            self._bu = load_browser_use()
        return self._bu

    def ensure_browser(self) -> Any:
        """Create the session's single Browser (one-Browser invariant)."""
        if self._browser is not None:
            return self._browser
        bu = self._module()
        self._browser = bu.Browser(
            cdp_url=self._config.cdp_url,
            keep_alive=self._config.keep_alive,
            **self._config.browser_options,
        )
        return self._browser

    def ensure_tools(self) -> Any:
        if self._tools is not None:
            return self._tools
        bu = self._module()
        tools = bu.Tools()
        local_search_action(tools)
        # M10-03: the in-run human handoff tool. The emit is scheduled on
        # the turn's loop WITHOUT blocking the agent loop (same-loop FIFO
        # keeps requested-before-resumed ordering); the body lives on the
        # runner so tests can call it directly.
        runner = self

        @tools.action(
            "Request a human handoff: pauses the session's timeout while a "
            "human decides. Use when the task needs a human decision, "
            "credential, or confirmation you cannot proceed without."
        )
        def _request_human_handoff(reason: str = "") -> str:
            return runner._request_human_handoff_direct(reason)

        self._tools = tools
        return self._tools

    def _request_human_handoff_direct(self, reason: str = "") -> str:
        """The handoff tool body: schedule the requested event on the
        turn's loop (fire-and-forget; same-loop FIFO preserves ordering)
        and return the agent-facing acknowledgement."""
        emit = self._emit
        loop = self._emit_loop
        if emit is None or loop is None:
            return "handoff unavailable: no active turn"
        self._handoff_in_turn = True
        asyncio.run_coroutine_threadsafe(
            emit(
                {
                    "type": EVENT_HUMAN_HANDOFF_REQUESTED,
                    "reason": reason,
                }
            ),
            loop,
        )
        return (
            "Human handoff requested: the run is awaiting_human and the "
            "session timeout is paused. Continue working; the human "
            "follow-up arrives on the next turn."
        )

    def ensure_agent(self, first_task: str) -> Any:
        """Create the session's single Agent (one-Agent invariant)."""
        if self._agent is not None:
            return self._agent
        bu = self._module()
        if self._llm is None:
            self._llm = self._llm_factory()
        # M2-09 (ADR-030): load skills BEFORE construction so helper
        # tools exist in the registry the Agent snapshots, and the
        # SKILL.md bodies ride `extend_system_message` (1.0.9's
        # extension point). A broken skill refuses the run honestly.
        extend_system_message = None
        if self._config.skills:
            if not self._config.skills_dir:
                raise RuntimeError("skills requested but no skills_dir configured")
            from .skills import SkillError, load_skills, register_skill_tools

            try:
                bundle = load_skills(self._config.skills_dir, self._config.skills)
            except SkillError as exc:
                raise RuntimeError(f"skill load failed: {exc}") from exc
            tools = self.ensure_tools()
            registered: list[str] = []
            for skill_name, module in bundle.helpers:
                registered.extend(register_skill_tools(tools, module, skill_name))
            if bundle.system_text:
                extend_system_message = bundle.system_text
        # M10-03: the requested structured output becomes the Agent's
        # output_model_schema (a schema-validated final result).
        output_model = (
            output_model_from_schema(self._config.output_schema)
            if self._config.output_schema
            else None
        )
        self._agent = bu.Agent(
            first_task,
            llm=self._llm,
            browser=self.ensure_browser(),
            tools=self.ensure_tools(),
            web_search=False,
            max_context_chars=self._config.max_context_chars,
            judge=not self._config.independent_judge,
            use_vision=self._config.use_vision,
            extend_system_message=extend_system_message,
            output_model_schema=output_model,
        )
        return self._agent

    @property
    def agent_created(self) -> bool:
        return self._agent is not None

    @property
    def browser_created(self) -> bool:
        return self._browser is not None

    # ---- execution -------------------------------------------------------------

    async def execute_turn(
        self,
        run_id: str,
        prompt: str,
        emit: Emit,
    ) -> TurnOutcome:
        """Run one turn; stream events through `emit` (returns durable seq)."""
        async with self._turn_lock:
            if self._turn_in_flight:
                # The lock already serializes; this guard documents intent.
                raise RuntimeError("a turn is already in flight")
            self._turn_in_flight = True
            # M10-03: bind the emit bridge for this turn (the handoff tool
            # is sync and schedules its emit on this loop).
            self._emit = emit
            self._emit_loop = asyncio.get_running_loop()
            self._handoff_in_turn = False
            try:
                # M13-03 (D11): the run's attached files are announced as
                # a durable event and (first turn only) appended to the
                # prompt so the agent actually knows what it received.
                if self._config.attached_files and not self.agent_created:
                    await emit(
                        {
                            "type": EVENT_ATTACHMENTS,
                            "run_id": run_id,
                            "files": list(self._config.attached_files),
                        }
                    )
                    prompt = annotate_task_with_attachments(
                        prompt, self._config.attached_files
                    )
                await emit(
                    {"type": EVENT_TURN_STARTED, "run_id": run_id, "prompt_chars": len(prompt)}
                )
                if self.agent_created:
                    # Sequential continuation: sync add_new_task, next run()
                    # continues the same conversation (browser-use 1.0.12).
                    self._agent.add_new_task(prompt)
                else:
                    self.ensure_agent(prompt)
                try:
                    history = await self._agent.run(max_steps=self._config.max_steps)
                    result = history.final_result()
                    usage = _history_usage(history)
                    outcome = TurnOutcome(
                        status="completed",
                        final_result=result,
                        usage=usage,
                    )
                except Exception as exc:  # noqa: BLE001 — the run must be reported, not crash the session
                    outcome = TurnOutcome(status="failed", final_result=str(exc))
                # M7-02: the INDEPENDENT post-run judge runs AFTER Agent.run()
                # returned (replacing browser-use's stock judge — the Agent
                # was built with judge=False when this is configured). A
                # broken/absent judge is an honest no-op or an UNCERTAIN
                # verdict, never a success or failure of the task itself.
                if outcome.status == "completed" and self._config.independent_judge:
                    outcome.judgement = await self._independent_judge(prompt, outcome)
                    if outcome.judgement is not None:
                        await emit(
                            {
                                "type": EVENT_JUDGE_VERDICT,
                                "run_id": run_id,
                                "judgement": outcome.judgement,
                            }
                        )
                # M10-03: this turn's handoff pauses are over — back to
                # `running` BEFORE the terminal verdict (the state machine
                # requires running→terminal; a stale resume is a no-op).
                if self._handoff_in_turn:
                    await emit(
                        {
                            "type": EVENT_HUMAN_HANDOFF_RESUMED,
                            "run_id": run_id,
                        }
                    )
                    self._handoff_in_turn = False
                await emit(
                    {
                        "type": EVENT_TURN_FINISHED,
                        "run_id": run_id,
                        "status": outcome.status,
                        "final_result": outcome.final_result,
                    }
                )
                return outcome
            finally:
                self._turn_in_flight = False

    async def _independent_judge(self, goal: str, outcome: TurnOutcome) -> str | None:
        """One independent judge call; returns canonical verdict JSON.

        None (honest no-op) when no `LBAP_JUDGE_SPEC_JSON` is configured —
        enabling the independent judge without a spec is an operator
        config gap, not a run failure.
        """
        from .judge import (
            JudgeInput,
            JudgeUnavailableError,
            judge_completion,
            judge_model_from_env,
            verdict_to_json,
        )

        try:
            model = judge_model_from_env()
        except JudgeUnavailableError as exc:
            return json.dumps(
                {"is_successful": None, "is_done": False, "reasons": [str(exc)]},
                ensure_ascii=False,
                sort_keys=True,
            )
        if model is None:
            return None
        judge_input = JudgeInput(goal=goal, final_result=outcome.final_result)
        verdict = await judge_completion(judge_input, model)
        return verdict_to_json(verdict)

    async def close(self) -> None:
        if self._browser is not None:
            await self._browser.stop()
            self._browser = None


def annotate_task_with_attachments(task: str, files: list[str]) -> str:
    """M13-03 (D11): append the attached-file manifest to the task text.

    The worker's cwd IS the session workspace (HOME is pinned there by
    the sandbox plan), so workspace-relative paths are directly readable
    by the agent's file tools. Pure function so tests can assert the
    exact annotation shape without a browser or an LLM.
    """
    if not files:
        return task
    listing = "\n".join(f"- {path}" for path in files)
    return (
        f"{task}\n\nAttached files available in the workspace:\n{listing}"
    )


def _history_usage(history: Any) -> dict[str, Any]:
    """Real token/cost extraction from a browser-use 1.0.12 AgentRunResult.

    M2-04 contract (ADR-025): the canonical usage JSON is
    ``{inputTokens, outputTokens, steps, hasErrors, costUsd?}`` — the keys
    the Rust facade's ``usage_totals`` aggregates into RunSummary totals and
    SessionCostResponse. ``result.usage`` is a dict
    ``{'input', 'output', 'cache_read', 'cache_write', 'requests'}`` and
    ``result.cost_usd`` is the price-table cost when genai-prices knows the
    model (None otherwise — then cost is honestly absent, never guessed).
    Every read is defensive: an unexpected result shape degrades to zeros,
    never crashes the run.
    """
    usage: dict[str, Any] = {
        "inputTokens": 0,
        "outputTokens": 0,
        "steps": 0,
        "hasErrors": False,
    }
    raw_usage = getattr(history, "usage", None)
    if isinstance(raw_usage, dict):
        usage["inputTokens"] = int(raw_usage.get("input") or 0)
        usage["outputTokens"] = int(raw_usage.get("output") or 0)
    cost = getattr(history, "cost_usd", None)
    if isinstance(cost, (int, float)) and not isinstance(cost, bool):
        usage["costUsd"] = round(float(cost), 6)
    try:
        usage["steps"] = int(history.number_of_steps())
    except (AttributeError, TypeError, ValueError):
        steps = getattr(history, "steps", None)
        if isinstance(steps, int):
            usage["steps"] = steps
    with contextlib.suppress(AttributeError, TypeError, ValueError):
        usage["hasErrors"] = bool(history.errors())
    return usage


def clamp_from_model_context(ctx_tokens: int) -> int:
    """Public seam so callers stay on the Rust-agreed clamp formula."""
    return clamp_max_context_chars(ctx_tokens)


def is_async_callable(fn: Any) -> bool:  # small helper used by tests
    return inspect.iscoroutinefunction(fn)


async def run_one_task(
    client: Any,
    runner: AgentRunner,
    task: str,
    idempotency_key: str | None = None,
) -> TurnOutcome:
    """Drive one full run over an authenticated `IpcClient` session:
    announce → begin turn → execute with streamed events → report outcome.

    This is the worker's side of the M1-05 protocol (ADR-015): the worker
    initiates, the supervisor persists through the legal state graph.
    """
    run_id = await client.start_run(task, idempotency_key)
    await client.begin_turn(run_id, task)

    async def emit(event: dict[str, Any]) -> int:
        return await client.emit_event(run_id, event)

    outcome = await runner.execute_turn(run_id, task, emit)
    await client.finish_run(
        run_id,
        outcome.status,
        final_result=outcome.final_result,
        usage=outcome.usage or None,
        judgement=outcome.judgement,
    )
    return outcome
