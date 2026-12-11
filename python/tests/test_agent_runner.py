"""AgentRunner invariant tests: one-Agent-one-Browser, sequential turns,
exact constructor kwargs, telemetry gate — with a fake browser_use module —
plus a real-construction smoke against the pinned browser-use 1.0.12 in the
locked venv (construction only: nothing connects, nothing runs).
"""

import asyncio
import json

import pytest

from host_worker.agent_runner import (
    AgentRunner,
    RunnerConfig,
    TurnOutcome,
    assert_telemetry_hostile,
    load_browser_use,
)
from host_worker.local_search import set_backend


class FakeBrowser:
    instances = 0

    def __init__(self, **kwargs):
        type(self).instances += 1
        self.kwargs = kwargs
        self.stopped = False

    async def stop(self):
        self.stopped = True


class FakeHistory:
    def __init__(self, result, steps=3):
        self._result = result
        self.history = list(range(steps))
        self.has_errors = lambda: False

    def final_result(self):
        return self._result


class FakeAgent:
    instances = 0

    def __init__(self, task, llm=None, **kwargs):
        type(self).instances += 1
        self.task = task
        self.kwargs = kwargs
        self.llm = llm
        self.added_tasks = []
        self.runs = 0
        self._fail_next = False

    def add_new_task(self, task):
        self.added_tasks.append(task)

    async def run(self, max_steps=100):
        self.runs += 1
        if self._fail_next:
            self._fail_next = False
            raise RuntimeError("the page ate the click")
        return FakeHistory(f"result after run {self.runs}")


class FakeBrowserUse:
    def __init__(self):
        self.Browser = FakeBrowser
        self.Agent = FakeAgent

    class Tools:
        def __init__(self):
            self.functions = []

        def action(self, description=""):
            def deco(fn):
                fn.description = description
                self.functions.append(fn)
                return fn

            return deco


def make_runner(**config_overrides):
    bu = FakeBrowserUse()
    FakeBrowser.instances = 0
    FakeAgent.instances = 0
    llm_factories = []
    llm_obj = object()

    def llm_factory():
        llm_factories.append(1)
        return llm_obj

    config = RunnerConfig(
        cdp_url=config_overrides.pop("cdp_url", "ws://127.0.0.1:9222/devtools/browser/x"),
        keep_alive=config_overrides.pop("keep_alive", True),
        max_context_chars=config_overrides.pop("max_context_chars", 4320),
        independent_judge=config_overrides.pop("independent_judge", False),
        **config_overrides,
    )
    return AgentRunner(config, llm_factory, browser_use_module=bu), bu, llm_factories


async def no_emit(event):
    return 1


def test_browser_and_agent_constructed_once_with_exact_kwargs():
    runner, bu, llm_factories = make_runner()
    browser = runner.ensure_browser()
    assert isinstance(browser, FakeBrowser)
    assert browser.kwargs == {
        "cdp_url": "ws://127.0.0.1:9222/devtools/browser/x",
        "keep_alive": True,
    }
    assert runner.ensure_browser() is browser, "one-Browser: second call returns the instance"

    agent = runner.ensure_agent("first task")
    assert agent.kwargs["browser"] is browser
    assert agent.kwargs["web_search"] is False
    assert agent.kwargs["max_context_chars"] == 4320
    assert agent.kwargs["judge"] is True
    assert agent.llm is not None
    assert runner.ensure_agent("second task") is agent, "one-Agent: never a second Agent"
    assert len(llm_factories) == 1
    assert FakeBrowser.instances == 1 and FakeAgent.instances == 1


def test_second_turn_continues_via_add_new_task_not_new_agent():
    runner, bu, _ = make_runner()

    async def flow():
        out1 = await runner.execute_turn("r1", "first prompt", no_emit)
        out2 = await runner.execute_turn("r1", "second prompt", no_emit)
        return out1, out2

    out1, out2 = asyncio.run(flow())
    agent = runner._agent
    assert agent.added_tasks == ["second prompt"]
    assert agent.runs == 2
    assert out1.status == out2.status == "completed"
    assert out2.final_result == "result after run 2"


def test_concurrent_turns_are_serialized_by_the_lock():
    runner, _, _ = make_runner()
    overlap = {"inside": 0, "max_inside": 0}

    original_run = FakeAgent.run

    async def tracking_run(self, max_steps=100):
        overlap["inside"] += 1
        overlap["max_inside"] = max(overlap["max_inside"], overlap["inside"])
        await asyncio.sleep(0.01)
        overlap["inside"] -= 1
        return FakeHistory("ok")

    FakeAgent.run = tracking_run
    try:

        async def flow():
            return await asyncio.gather(
                runner.execute_turn("r", "a", no_emit),
                runner.execute_turn("r", "b", no_emit),
            )

        asyncio.run(flow())
    finally:
        FakeAgent.run = original_run

    assert overlap["max_inside"] == 1, "turns must never overlap"


def test_agent_failure_becomes_failed_outcome_not_a_crash():
    runner, _, _ = make_runner()

    async def flow():
        await runner.execute_turn("r", "warmup", no_emit)  # creates the agent
        runner._agent._fail_next = True
        return await runner.execute_turn("r", "doomed", no_emit)

    outcome = asyncio.run(flow())
    assert isinstance(outcome, TurnOutcome)
    assert outcome.status == "failed"
    assert "ate the click" in outcome.final_result


def test_telemetry_gate_blocks_import_when_not_hostile(monkeypatch):
    monkeypatch.delenv("ANONYMIZED_TELEMETRY", raising=False)
    with pytest.raises(Exception, match="ANONYMIZED_TELEMETRY"):
        assert_telemetry_hostile({})
    # And the loader refuses too:
    with pytest.raises(Exception, match="ANONYMIZED_TELEMETRY"):
        load_browser_use()


def test_independent_judge_config_passes_judge_false():
    runner, _, _ = make_runner(independent_judge=True)
    runner.ensure_agent("t")
    assert runner._agent.kwargs["judge"] is False


def test_run_one_task_announces_streams_and_finishes(tmp_path):
    """Wire run_one_task against a FakeSupervisor session (real UDS)."""
    from tests.test_ipc_client import FakeSupervisor

    runner, bu, _ = make_runner()

    async def flow():
        supervisor = await FakeSupervisor(tmp_path / "ipc.sock", "tok-1").start()
        try:
            from host_worker.ipc_client import IpcClient

            client = await IpcClient.connect(supervisor.socket_path, "tok-1")
            events = []
            holder = {}

            async def emit_with_run(event):
                events.append(event)
                return await client.emit_event(holder["run_id"], event)

            # The same sequence run_one_task performs (announced → streamed
            # → finished); run_one_task itself is exercised in CI by the
            # cross-language demo script.
            holder["run_id"] = await client.start_run("do the thing", "k1")
            await client.begin_turn(holder["run_id"], "do the thing")
            outcome = await runner.execute_turn(holder["run_id"], "do the thing", emit_with_run)
            holder["outcome"] = outcome
            await client.finish_run(
                holder["run_id"], outcome.status, outcome.final_result, outcome.usage
            )
            await client.shutdown()
            await client.close()
            return supervisor, holder, events
        finally:
            await supervisor.stop()

    supervisor, holder, events = asyncio.run(flow())
    assert holder["outcome"].status == "completed"
    types = [f["type"] for f in supervisor.frames]
    assert types == [
        "hello",
        "run.start",
        "run.turn",
        "run.event",
        "run.event",
        "run.done",
        "shutdown",
    ]
    assert events[0]["type"] == "turn_started"
    assert events[-1]["type"] == "turn_finished"
    assert supervisor.frames[-2]["final_result"] == "result after run 1"


# ---------------------------------------------------------------------------
# Real pinned browser-use 1.0.12 construction smoke (venv from uv.lock).
# ---------------------------------------------------------------------------


def test_real_import_refused_without_kill_switch(monkeypatch):
    monkeypatch.delenv("ANONYMIZED_TELEMETRY", raising=False)
    with pytest.raises(Exception, match="ANONYMIZED_TELEMETRY"):
        load_browser_use()


def test_real_pinned_construction_smoke(monkeypatch):
    """Real Browser + Agent construction from the pinned venv, offline:
    construction performs no connection and no model call; it validates our
    exact kwargs against the real 1.0.12 API surface."""
    monkeypatch.setenv("ANONYMIZED_TELEMETRY", "false")
    bu = load_browser_use()
    assert bu.__version__ == "1.0.12"

    browser = bu.Browser(
        cdp_url="ws://127.0.0.1:1/devtools/browser/never-connected",
        keep_alive=True,
    )
    tools = bu.Tools()
    from host_worker.local_search import local_search_action

    local_search_action(tools)
    assert len(tools.functions) == 1, "local search action registered on real Tools"

    # browser-use 1.0.12 rejects duck-typed LLMs: it requires a Pydantic AI
    # Model (or model string) — so the smoke builds the REAL model through
    # the worker's factory against a never-contacted local base_url.
    from host_worker.model_factory import build_model

    model = build_model('{"model": "qwen3-8b", "base_url": "http://127.0.0.1:9/v1"}')
    agent = bu.Agent(
        "smoke task",
        llm=model,
        browser=browser,
        tools=tools,
        web_search=False,
        max_context_chars=4320,
        judge=False,
    )
    assert agent.task == "smoke task"
    assert agent._tasks == ["smoke task"]
    agent.add_new_task("follow-up")
    assert agent._tasks == ["smoke task", "follow-up"]


def test_local_search_backend_pluggable_and_honest():
    set_backend(lambda q: {"status": "ok", "hits": [f"hit for {q}"]})
    try:
        from host_worker.local_search import run_local_search

        result = run_local_search("rust tokio")
        assert result == {"status": "ok", "hits": ["hit for rust tokio"]}
    finally:
        set_backend(None)
    result = run_local_search("anything")
    assert result["status"] == "unavailable"


def test_history_usage_extracts_the_109_result_shape() -> None:
    """M2-04 (ADR-025): usage JSON comes from browser-use 1.0.12's
    AgentRunResult — usage dict + cost_usd + number_of_steps()/errors()."""
    from host_worker.agent_runner import _history_usage

    class FakeResult109:
        usage = {"input": 1250, "output": 340, "cache_read": 10, "cache_write": 5, "requests": 3}
        cost_usd = 0.004248

        def number_of_steps(self) -> int:
            return 3

        def errors(self) -> list[str]:
            return []

    usage = _history_usage(FakeResult109())
    assert usage == {
        "inputTokens": 1250,
        "outputTokens": 340,
        "steps": 3,
        "hasErrors": False,
        "costUsd": 0.004248,
    }


def test_history_usage_degrades_to_honest_zeros_on_unknown_shape() -> None:
    """An unexpected result object never crashes the run: zeros, no cost."""
    from host_worker.agent_runner import _history_usage

    class LegacyResult:  # no usage attribute at all
        pass

    usage = _history_usage(LegacyResult())
    assert usage == {"inputTokens": 0, "outputTokens": 0, "steps": 0, "hasErrors": False}
    assert "costUsd" not in usage


def test_history_usage_counts_failed_run_tokens_without_cost() -> None:
    """genai-prices not knowing the model -> cost_usd None -> no costUsd key;
    tokens still counted (failed runs' usage is real usage, 1.0.9 §634)."""
    from host_worker.agent_runner import _history_usage

    class UnpricedResult:
        usage = {"input": 500, "output": 120, "cache_read": 0, "cache_write": 0, "requests": 1}
        cost_usd = None

        def number_of_steps(self) -> int:
            return 1

        def errors(self) -> list[str]:
            return ["backend died"]

    usage = _history_usage(UnpricedResult())
    assert usage["inputTokens"] == 500
    assert usage["outputTokens"] == 120
    assert usage["hasErrors"] is True
    assert "costUsd" not in usage


# ---- M7-02: the independent judge actually runs after Agent.run() ----------

class _FakeJudgeModel:
    """Duck-typed pydantic-ai model: judge_completion only needs to exist."""


def test_independent_judge_runs_and_verdict_rides_the_outcome(monkeypatch):
    asyncio.run(_independent_judge_runs_and_verdict_rides_the_outcome(monkeypatch))


async def _independent_judge_runs_and_verdict_rides_the_outcome(monkeypatch):
    runner, _bu, _ = make_runner(independent_judge=True)

    class _FakeHistory:
        def final_result(self):
            return "the page title is LBAP"

    class _FakeAgent:
        async def run(self, max_steps=None):
            return _FakeHistory()

        def add_new_task(self, _prompt):
            raise AssertionError("first turn must construct, not continue")

    def _fake_ensure_agent(first_task):
        runner._agent = _FakeAgent()
        return runner._agent

    monkeypatch.setattr(runner, "ensure_agent", _fake_ensure_agent)

    captured = {}

    def _fake_judge_model_from_env():
        captured["called"] = True
        return _FakeJudgeModel()

    async def _fake_judge_completion(judge_input, model):
        captured["goal"] = judge_input.goal
        captured["final_result"] = judge_input.final_result
        from host_worker.judge import JudgeVerdict

        return JudgeVerdict(is_successful=True, is_done=True, reasons=["evidence ok"])

    import host_worker.judge as judge_mod

    monkeypatch.setattr(judge_mod, "judge_model_from_env", _fake_judge_model_from_env)
    monkeypatch.setattr(judge_mod, "judge_completion", _fake_judge_completion)

    events = []

    async def emit(event):
        events.append(event)
        return 1

    outcome = await runner.execute_turn("run-1", "report the title", emit)
    assert outcome.status == "completed"
    assert captured.get("called") is True, "judge model must be built"
    assert captured.get("goal") == "report the title"
    assert captured.get("final_result") == "the page title is LBAP"
    assert outcome.judgement is not None, "verdict must ride the outcome"
    assert json.loads(outcome.judgement)["is_successful"] is True
    verdict_events = [e for e in events if e.get("type") == "judge_verdict"]
    assert len(verdict_events) == 1, "exactly one judge_verdict event"
    assert verdict_events[0]["run_id"] == "run-1"


def test_independent_judge_without_spec_is_an_honest_no_op(monkeypatch):
    asyncio.run(_independent_judge_without_spec(monkeypatch))


async def _independent_judge_without_spec(monkeypatch):
    runner, _bu, _ = make_runner(independent_judge=True)

    class _FakeHistory:
        def final_result(self):
            return "done"

    class _FakeAgent:
        async def run(self, max_steps=None):
            return _FakeHistory()

        def add_new_task(self, _prompt):
            raise AssertionError("first turn must construct, not continue")

    def _fake_ensure(first_task):
        runner._agent = runner._agent or _FakeAgent()
        return runner._agent

    monkeypatch.setattr(runner, "ensure_agent", _fake_ensure)

    import host_worker.judge as judge_mod

    monkeypatch.setattr(judge_mod, "judge_model_from_env", lambda: None)

    events = []

    async def emit(event):
        events.append(event)
        return 1

    outcome = await runner.execute_turn("run-2", "task", emit)
    assert outcome.status == "completed"
    assert outcome.judgement is None, "no spec configured = no verdict, never a fake one"
    assert not [e for e in events if e.get("type") == "judge_verdict"]


def test_independent_judge_failure_is_uncertain_not_failed(monkeypatch):
    asyncio.run(_independent_judge_failure_is_uncertain(monkeypatch))


async def _independent_judge_failure_is_uncertain(monkeypatch):
    runner, _bu, _ = make_runner(independent_judge=True)

    class _FakeHistory:
        def final_result(self):
            return "done"

    class _FakeAgent:
        async def run(self, max_steps=None):
            return _FakeHistory()

        def add_new_task(self, _prompt):
            raise AssertionError("first turn must construct, not continue")

    def _fake_ensure(first_task):
        runner._agent = runner._agent or _FakeAgent()
        return runner._agent

    monkeypatch.setattr(runner, "ensure_agent", _fake_ensure)

    import host_worker.judge as judge_mod

    def _boom():
        raise judge_mod.JudgeUnavailableError("invalid LBAP_JUDGE_SPEC_JSON: bad spec")

    monkeypatch.setattr(judge_mod, "judge_model_from_env", _boom)

    async def emit(event):
        return 1

    outcome = await runner.execute_turn("run-3", "task", emit)
    assert outcome.status == "completed", "a broken judge config must not fail the run"
    assert outcome.judgement is not None
    verdict = json.loads(outcome.judgement)
    assert verdict["is_successful"] is None, "broken judge = UNCERTAIN"
    assert any("invalid LBAP_JUDGE_SPEC_JSON" in r for r in verdict["reasons"])

# --------------------------------------------------- M10-03 handoff/schema

def test_output_model_from_schema_builds_a_strict_model():
    from host_worker.agent_runner import output_model_from_schema
    model = output_model_from_schema({
        "type": "object",
        "properties": {
            "answer": {"type": "string"},
            "score": {"type": "number"},
        },
        "required": ["answer"],
    })
    inst = model.model_validate({"answer": "hi"})
    assert inst.answer == "hi"
    assert inst.score is None  # optional field
    import pydantic
    with pytest.raises(pydantic.ValidationError):
        model.model_validate({"score": 1.0})  # required answer missing


def test_output_model_from_schema_refuses_non_objects():
    from host_worker.agent_runner import output_model_from_schema
    with pytest.raises(ValueError):
        output_model_from_schema({"type": "array", "items": {}})


def test_request_human_handoff_emits_via_the_turn_loop():
    import asyncio

    from host_worker.agent_runner import (
        EVENT_HUMAN_HANDOFF_REQUESTED,
        AgentRunner,
        RunnerConfig,
    )

    emitted: list[dict] = []

    async def emit(event: dict) -> int:
        emitted.append(event)
        return len(emitted)

    runner = AgentRunner(
        RunnerConfig(cdp_url="http://127.0.0.1:9"),
        llm_factory=lambda: (_ for _ in ()).throw(RuntimeError("no llm in this test")),
    )

    async def go():
        runner._emit = emit
        runner._emit_loop = asyncio.get_running_loop()
        result = runner._request_human_handoff_direct("need a credential")
        assert "awaiting_human" in result
        await asyncio.sleep(0.05)  # let the scheduled emit run

    asyncio.run(go())
    assert any(e.get("type") == EVENT_HUMAN_HANDOFF_REQUESTED for e in emitted)

