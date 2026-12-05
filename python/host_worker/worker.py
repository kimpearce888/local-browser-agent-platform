"""Worker entrypoint.

    python -m host_worker --self-check
    python -m host_worker --serve

`--self-check` runs the deterministic pre-flight (telemetry kill-switch,
cloud-key absence, locked versions) without a browser or an LLM server.

`--serve` connects to the Rust supervisor over the session Unix socket
(`lbap.ipc.v1`) and executes exactly one announced run from the session
env (ADR-015: worker-initiated runs; the driving supervisor lands in
M1-06). Required env:
    LBAP_IPC_SOCKET        path of the supervisor's session socket
    LBAP_IPC_TOKEN_FD /    one-time token via inherited FD or 0600 file
    LBAP_IPC_TOKEN_FILE    (never argv)
    LBAP_SESSION_CDP_URL   the browser handle's cdp endpoint
    LBAP_MODEL_SPEC_JSON   {"model": ..., "base_url": ..., "api_key"?}
    LBAP_MODEL_CTX_TOKENS  model context length for the clamp formula
    LBAP_RUN_TASK          the task to run
    LBAP_RUN_IDEMPOTENCY_KEY  optional retry-safe key
"""

from __future__ import annotations

import argparse
import asyncio
import json
import os
import sys

from .agent_runner import AgentRunner, RunnerConfig, run_one_task
from .clamp import max_context_chars as clamp_max_context_chars
from .ipc_client import IpcClient, TokenSourceError, token_from_environment
from .model_factory import ModelSpecError, build_model
from .version_check import CloudKeyPresentError, VersionMismatchError, run_self_check

SOCKET_ENV = "LBAP_IPC_SOCKET"
CDP_URL_ENV = "LBAP_SESSION_CDP_URL"
MODEL_SPEC_ENV = "LBAP_MODEL_SPEC_JSON"
MODEL_CTX_ENV = "LBAP_MODEL_CTX_TOKENS"
RUN_TASK_ENV = "LBAP_RUN_TASK"
RUN_KEY_ENV = "LBAP_RUN_IDEMPOTENCY_KEY"


def _serve_env_problem() -> str | None:
    """Return the first missing/malformed serve requirement, if any."""
    target = os.environ
    if not target.get(SOCKET_ENV):
        return f"{SOCKET_ENV} is required for --serve"
    if not target.get(CDP_URL_ENV):
        return f"{CDP_URL_ENV} is required for --serve"
    if not target.get(MODEL_SPEC_ENV):
        return f"{MODEL_SPEC_ENV} is required for --serve"
    if not target.get(RUN_TASK_ENV):
        return f"{RUN_TASK_ENV} is required for --serve"
    ctx = target.get(MODEL_CTX_ENV, "")
    if not ctx.isdigit() or int(ctx) <= 0:
        return f"{MODEL_CTX_ENV} must be a positive integer"
    try:
        json.loads(target[MODEL_SPEC_ENV])
    except json.JSONDecodeError as exc:
        return f"{MODEL_SPEC_ENV} is not valid JSON: {exc}"
    return None


def serve_once() -> int:
    """Self-check → connect → one run → graceful shutdown → exit code."""
    try:
        run_self_check()
    except (VersionMismatchError, CloudKeyPresentError) as exc:
        print(json.dumps({"status": "error", "reason": str(exc)}))
        return 1

    problem = _serve_env_problem()
    if problem:
        print(json.dumps({"status": "error", "reason": problem}))
        return 2

    try:
        token = token_from_environment()
    except TokenSourceError as exc:
        print(json.dumps({"status": "error", "reason": str(exc)}))
        return 2

    ctx_tokens = int(os.environ[MODEL_CTX_ENV])
    config = RunnerConfig(
        cdp_url=os.environ[CDP_URL_ENV],
        keep_alive=os.environ.get("LBAP_WORKER_KEEP_ALIVE", "1") not in ("0", "false"),
        max_context_chars=clamp_max_context_chars(ctx_tokens),
        independent_judge=os.environ.get("LBAP_INDEPENDENT_JUDGE", "0") == "1",
    )

    async def _run() -> int:
        try:
            runner = AgentRunner(config, lambda: build_model(os.environ[MODEL_SPEC_ENV]))
            client = await IpcClient.connect(os.environ[SOCKET_ENV], token)
            try:
                outcome = await run_one_task(
                    client,
                    runner,
                    os.environ[RUN_TASK_ENV],
                    os.environ.get(RUN_KEY_ENV) or None,
                )
                await client.shutdown()
            finally:
                await runner.close()
                await client.close()
            print(json.dumps({"status": "ok", "outcome": outcome.status}))
            return 0 if outcome.status == "completed" else 1
        except (ModelSpecError, TokenSourceError, OSError) as exc:
            print(json.dumps({"status": "error", "reason": str(exc)}))
            return 2

    return asyncio.run(_run())


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="lbap-host-worker")
    parser.add_argument(
        "--self-check",
        action="store_true",
        help="verify telemetry kill-switch, cloud-key absence, and locked versions",
    )
    parser.add_argument(
        "--serve",
        action="store_true",
        help="connect to the supervisor socket and execute the session env's run",
    )
    args = parser.parse_args(argv)
    if args.serve:
        return serve_once()
    if not args.self_check:
        print(json.dumps({"error": "no mode selected; pass --self-check or --serve"}))
        return 2
    try:
        report = run_self_check()
    except (VersionMismatchError, CloudKeyPresentError) as exc:
        print(json.dumps({"status": "error", "reason": str(exc)}))
        return 1
    print(json.dumps({"status": "ok", **report}))
    return 0


if __name__ == "__main__":
    sys.exit(main())
