"""M2-09 (ADR-030): SKILL.md / agent_helpers.py native compatibility.

Unit tests for the layout/frontmatter/helpers machinery plus a REAL
browser-use 1.0.9 registration smoke: helpers actually land in the
Tools registry, not a fake.
"""

import textwrap

import pytest

from host_worker.agent_runner import AgentRunner, RunnerConfig, assert_telemetry_hostile
from host_worker.skills import (
    HELPERS_FILE,
    SKILL_FILE,
    SkillError,
    load_helpers,
    load_skills,
    parse_skill_md,
    register_skill_tools,
)

SKILL_MD = textwrap.dedent(
    """\
    ---
    name: checkout-monitor
    description: "Watch a checkout flow and report stock changes."
    homepage: https://example.test/checkout-monitor
    metadata:
      {
        "openclaw": {"requires": {"bins": ["browser-use"]}},
      }
    ---

    # Checkout monitor

    Use `stock_probe(url)` on the product page. Report deltas, not absolutes.
    """
)

HELPERS_PY = textwrap.dedent(
    '''\
    """Helpers for the checkout-monitor skill."""

    import asyncio


    def stock_probe(url: str) -> str:
        """Probe a product URL and return the stock line."""
        return f"stock@{url}"


    async def async_probe(url: str) -> str:
        """Async probe for slow pages."""
        return f"async-stock@{url}"


    def _private_helper() -> str:
        return "never registered"
    '''
)


@pytest.fixture()
def skill_dir(tmp_path):
    sdir = tmp_path / "checkout-monitor"
    sdir.mkdir()
    (sdir / SKILL_FILE).write_text(SKILL_MD, encoding="utf-8")
    (sdir / HELPERS_FILE).write_text(HELPERS_PY, encoding="utf-8")
    return tmp_path


def test_parse_skill_md_frontmatter_subset():
    skill = parse_skill_md(SKILL_MD)
    assert skill.name == "checkout-monitor"
    assert skill.description.startswith("Watch a checkout flow")
    assert skill.homepage == "https://example.test/checkout-monitor"
    assert "stock_probe(url)" in skill.body
    assert not skill.body.startswith("---")


def test_parse_skill_md_requires_name_and_description():
    with pytest.raises(SkillError, match="missing 'name'"):
        parse_skill_md("---\ndescription: x\n---\nbody")
    with pytest.raises(SkillError, match="missing 'description'"):
        parse_skill_md("---\nname: x\n---\nbody")
    with pytest.raises(SkillError, match="must start"):
        parse_skill_md("no frontmatter")
    with pytest.raises(SkillError, match="not closed"):
        parse_skill_md("---\nname: x\nnever closed")


def test_load_helpers_compiles_and_executes(skill_dir):
    module = load_helpers(skill_dir / "checkout-monitor" / HELPERS_FILE)
    assert module.stock_probe("u") == "stock@u"
    assert asyncio_ok(module)


def asyncio_ok(module) -> bool:
    import asyncio

    return asyncio.iscoroutinefunction(module.async_probe)


def test_load_helpers_reports_syntax_errors(skill_dir):
    (skill_dir / "broken").mkdir()
    (skill_dir / "broken" / HELPERS_FILE).write_text("def oops(:\n", encoding="utf-8")
    with pytest.raises(SkillError, match=r"line 1"):
        load_helpers(skill_dir / "broken" / HELPERS_FILE)


def test_load_skills_assembles_system_text_and_helpers(skill_dir):
    bundle = load_skills(skill_dir, ["checkout-monitor"])
    assert bundle.system_text.startswith("## Skill: checkout-monitor")
    assert "stock_probe(url)" in bundle.system_text
    assert [name for name, _mod in bundle.helpers] == ["checkout-monitor"]
    assert asyncio_ok(bundle.helpers[0][1])


def test_load_skills_name_mismatch_and_missing_are_honest(skill_dir):
    (skill_dir / "mismatch").mkdir()
    (skill_dir / "mismatch" / SKILL_FILE).write_text(
        "---\nname: other\ndescription: mismatched\n---\nbody", encoding="utf-8"
    )
    with pytest.raises(SkillError, match="does not match"):
        load_skills(skill_dir, ["mismatch"])
    with pytest.raises(SkillError, match="not found"):
        load_skills(skill_dir, ["ghost"])


def test_register_skill_tools_with_real_browser_use(monkeypatch):
    """The REAL pinned 1.0.9: helpers become callable tools in the registry."""
    monkeypatch.setenv("ANONYMIZED_TELEMETRY", "false")
    assert_telemetry_hostile()
    from host_worker.agent_runner import load_browser_use

    bu = load_browser_use()
    tools = bu.Tools()
    module = load_helpers_text(HELPERS_PY)
    registered = register_skill_tools(tools, module, "checkout-monitor")
    assert set(registered) == {
        "checkout-monitor.stock_probe",
        "checkout-monitor.async_probe",
    }
    names = {tool.name for tool in tools.registry.functions}
    assert "stock_probe" in names, names
    assert "async_probe" in names, names
    assert "_private_helper" not in names
    probe = next(t for t in tools.registry.functions if t.name == "stock_probe")
    assert "Probe a product URL" in (probe.description or "")


def load_helpers_text(source: str):
    import tempfile
    from pathlib import Path

    with tempfile.TemporaryDirectory() as td:
        path = Path(td) / HELPERS_FILE
        path.write_text(source, encoding="utf-8")
        return load_helpers(path)


def test_runner_wires_skills_into_agent_construction(skill_dir):
    """Fake-module runner: skill body rides extend_system_message, helpers
    land in the Tools registry BEFORE the Agent is constructed."""

    calls: list[str] = []

    class FakeAgent:
        agent_kwargs: dict = {}

        def __init__(self, task, llm=None, **kwargs):
            self.kwargs = kwargs
            type(self).agent_kwargs = kwargs
            self.runs = 0

        def add_new_task(self, task):
            calls.append(task)

        async def run(self, max_steps=100):
            self.runs += 1

            class H:
                def final_result(self):
                    return "ok"

                def has_errors(self):
                    return False

            return H()

    class FakeBrowser:
        def __init__(self, **kwargs):
            self.kwargs = kwargs

        async def stop(self):
            pass

    registered_now: list[str] = []

    class FakeTools:
        def __init__(self):
            self.functions = []

        def action(self, description=""):
            def deco(fn):
                fn.description = description
                self.functions.append(fn)
                registered_now.append(fn.__name__)
                return fn

            return deco

    class FakeBu:
        Browser = FakeBrowser
        Agent = FakeAgent
        Tools = FakeTools

    config = RunnerConfig(
        cdp_url="ws://127.0.0.1:9222/devtools/browser/x",
        skills_dir=str(skill_dir),
        skills=["checkout-monitor"],
    )
    runner = AgentRunner(config, lambda: object(), browser_use_module=FakeBu())

    async def go():
        await runner.execute_turn("r1", "watch stock", no_emit)

    import asyncio

    asyncio.run(go())
    assert registered_now[0] == "lbap_local_search"  # runner-owned, always first
    # M10-03: the runner-owned human-handoff tool registers before the
    # skills (the registry order: local_search, handoff, skills…).
    assert registered_now[1] == "_request_human_handoff"
    assert registered_now[2:] == ["async_probe", "stock_probe"]
    extend = FakeAgent.agent_kwargs["extend_system_message"]
    assert extend is not None and "stock_probe(url)" in extend


async def no_emit(event):
    return 1
