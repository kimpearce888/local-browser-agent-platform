#!/usr/bin/env python3
"""Cross-language integration client: drives a full lbap.ipc.v1 run
lifecycle against the Rust `ipc_session_demo` binary over a REAL Unix
socket (ADR-015 evidence). Run via scripts/cross_language_ipc_demo.sh.
"""

from __future__ import annotations

import asyncio
import json
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(REPO_ROOT / "python"))

from host_worker.agent_runner import AgentRunner, RunnerConfig, load_browser_use  # noqa: E402
from host_worker.ipc_client import IpcClient, read_token_from_file  # noqa: E402
from host_worker.telemetry import disable_telemetry  # noqa: E402


class DemoLlm:
    """Never called in the demo: the FakeBrowserUse module below runs instead."""


class FakeBrowser:
    def __init__(self, **kwargs):
        self.kwargs = kwargs

    async def stop(self):
        pass


class FakeHistory:
    history = [1, 2]
    has_errors = lambda self: False  # noqa: E731

    def final_result(self):
        return "demo run completed over a real Rust server"


class FakeAgent:
    def __init__(self, task, llm=None, **kwargs):
        self.task = task
        self.kwargs = kwargs
        self.added = []

    def add_new_task(self, task):
        self.added.append(task)

    async def run(self, max_steps=100):
        return FakeHistory()


class FakeTools:
    def __init__(self):
        self.functions = []

    def action(self, description=""):
        def deco(fn):
            fn.description = description
            self.functions.append(fn)
            return fn

        return deco


class FakeBrowserUse:
    Browser = FakeBrowser
    Agent = FakeAgent
    Tools = FakeTools

    @staticmethod
    def __version__():
        return "1.0.9"


async def main(session_dir: str) -> int:
    disable_telemetry()
    socket_path = Path(session_dir) / "ipc.sock"
    token = read_token_from_file(Path(session_dir) / "ipc.token")

    runner = AgentRunner(
        RunnerConfig(cdp_url="ws://127.0.0.1:9222/devtools/browser/demo", keep_alive=True),
        DemoLlm,
        browser_use_module=FakeBrowserUse,
    )
    client = await IpcClient.connect(socket_path, token)
    try:
        run_id = await client.start_run("prove the Rust<->Python session channel", "demo-key-1")
        await client.begin_turn(run_id, "prove the Rust<->Python session channel")

        async def emit(event):
            return await client.emit_event(run_id, event)

        outcome = await runner.execute_turn(run_id, "prove the Rust<->Python session channel", emit)
        await client.finish_run(run_id, outcome.status, outcome.final_result, outcome.usage)
        await client.shutdown()
    finally:
        await client.close()

    print(json.dumps({"status": "ok", "final_result": outcome.final_result}))
    return 0


if __name__ == "__main__":
    sys.exit(asyncio.run(main(sys.argv[1])))
