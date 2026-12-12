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
    LBAP_MODEL_SPEC_JSON   {"model": ..., "base_url": ..., "ctx_tokens"?,
                            "vision"?, "dialect"?} (ADR-016 contract)
    LBAP_MODEL_CTX_TOKENS  fallback context length when the server never
                           advertised one (spec ctx_tokens is authoritative)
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
from .browser_options import BrowserOptionsError, browser_options_from_env
from .clamp import effective_context_chars
from .clamp import max_context_chars as clamp_max_context_chars
from .ipc_client import IpcClient, TokenSourceError, token_from_environment
from .local_search import set_backend
from .model_factory import ModelSpecError, build_model
from .search_backends import SearchBackendConfigError, configure_from_env
from .version_check import CloudKeyPresentError, VersionMismatchError, run_self_check

SOCKET_ENV = "LBAP_IPC_SOCKET"
CDP_URL_ENV = "LBAP_SESSION_CDP_URL"
MODEL_SPEC_ENV = "LBAP_MODEL_SPEC_JSON"
MODEL_CTX_ENV = "LBAP_MODEL_CTX_TOKENS"
RUN_TASK_ENV = "LBAP_RUN_TASK"
RUN_KEY_ENV = "LBAP_RUN_IDEMPOTENCY_KEY"


def _env_wants_vision(spec_json: str) -> bool:
    """Text-Only DOM Mode decision (PRD FR-06, M1-07): screenshots only go
    to models the discovery engine flagged as vision-capable. Everything
    else runs text-only (`use_vision=False` in browser-use 1.0.12 terms —
    no screenshot ever reaches the model; the loop annotates "read the
    page as text" instead). Unknown/absent `vision` → False (safe default)."""
    try:
        spec = json.loads(spec_json)
    except json.JSONDecodeError:
        return False
    return isinstance(spec, dict) and spec.get("vision") is True


def _resolve_use_vision(spec_json: str) -> bool:
    """M13-03 (D10): the per-run `useVision` override wins.

    The control plane forwards the composer's per-run choice as
    `LBAP_USE_VISION` (1/0). Absent → the model-spec `vision` flag keeps
    its existing authority (discovery-engine default, unchanged behavior
    for SDK/CLI runs that never set the override).
    """
    override = os.environ.get("LBAP_USE_VISION", "").strip().lower()
    if override in ("0", "false"):
        return False
    if override in ("1", "true"):
        return True
    return _env_wants_vision(spec_json)


def _attached_files_from_env() -> list[str]:
    """M13-03 (D11): the run's `attachedFileIds`, resolved by the control
    plane into workspace-relative paths and forwarded as JSON."""
    raw = os.environ.get("LBAP_ATTACHED_FILES_JSON", "").strip()
    if not raw:
        return []
    try:
        parsed = json.loads(raw)
    except json.JSONDecodeError:
        return []
    if not isinstance(parsed, list):
        return []
    return [str(entry) for entry in parsed if str(entry).strip()]


def resolve_ctx_tokens(spec_json: str, ctx_env: str | None) -> tuple[int | None, str | None]:
    """Resolve the model context length for the clamp formula (M1-07a).

    Authority order: the resolved spec JSON's `ctx_tokens` (written by the
    Rust discovery engine from LIVE server metadata, ADR-016) wins; the
    explicit `LBAP_MODEL_CTX_TOKENS` env is the fallback for operators
    configuring models that were never discovered; `None` means "server
    did not advertise" and callers keep browser-use's stock budget
    (`effective_context_chars(None)`).

    Returns (ctx_tokens | None, problem | None).
    """
    spec_ctx: int | None = None
    try:
        spec = json.loads(spec_json)
    except json.JSONDecodeError as exc:
        return None, f"{MODEL_SPEC_ENV} is not valid JSON: {exc}"
    if isinstance(spec, dict) and "ctx_tokens" in spec:
        value = spec["ctx_tokens"]
        if not isinstance(value, int) or isinstance(value, bool) or value <= 0:
            return None, f"{MODEL_SPEC_ENV} ctx_tokens must be a positive integer, got {value!r}"
        spec_ctx = value
    if ctx_env is not None and (not ctx_env.isdigit() or int(ctx_env) <= 0):
        return None, f"{MODEL_CTX_ENV} must be a positive integer"
    # The discovery-provided value is authoritative; the env only fills the
    # gap when the server never advertised a context length.
    return (spec_ctx if spec_ctx is not None else (int(ctx_env) if ctx_env else None)), None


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
    _, problem = resolve_ctx_tokens(target[MODEL_SPEC_ENV], target.get(MODEL_CTX_ENV))
    if problem:
        return problem
    if target.get("LBAP_SKILLS", "").strip() and not target.get("LBAP_SKILLS_DIR"):
        return "LBAP_SKILLS requires LBAP_SKILLS_DIR"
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

    # Local search backend (M1-07): loud at startup, never mid-task. `off`
    # keeps the honest "unavailable" answer for the browser-use tool.
    try:
        set_backend(configure_from_env())
    except SearchBackendConfigError as exc:
        print(json.dumps({"status": "error", "reason": str(exc)}))
        return 2

    # Supervisor browser options (M1-08): allowlisted, path-free; a path
    # key here is a split-sandbox violation and refuses to start.
    try:
        browser_options = browser_options_from_env()
    except BrowserOptionsError as exc:
        print(json.dumps({"status": "error", "reason": str(exc)}))
        return 2

    ctx_tokens, ctx_problem = resolve_ctx_tokens(
        os.environ[MODEL_SPEC_ENV], os.environ.get(MODEL_CTX_ENV)
    )
    config = RunnerConfig(
        cdp_url=os.environ[CDP_URL_ENV],
        keep_alive=os.environ.get("LBAP_WORKER_KEEP_ALIVE", "1") not in ("0", "false"),
        # None keeps browser-use's stock budget (server never advertised).
        max_context_chars=(
            clamp_max_context_chars(ctx_tokens)
            if ctx_tokens is not None
            else effective_context_chars(None)
        ),
        independent_judge=os.environ.get("LBAP_INDEPENDENT_JUDGE", "0") == "1",
        # M13-03 (D10): the per-run useVision override wins; absent → the
        # model-spec `vision` flag keeps its existing authority.
        use_vision=_resolve_use_vision(os.environ.get(MODEL_SPEC_ENV, "")),
        # M13-03 (D11): the caller-attached files (workspace-relative).
        attached_files=_attached_files_from_env(),
        browser_options=browser_options,
        # M2-09 (ADR-030): skills the supervisor selected for this run.
        skills_dir=os.environ.get("LBAP_SKILLS_DIR") or None,
        skills=[s.strip() for s in os.environ.get("LBAP_SKILLS", "").split(",") if s.strip()],
        # M10-03: the requested structured output (simple JSON Schema).
        output_schema=(
            json.loads(os.environ["LBAP_RUN_OUTPUT_SCHEMA"])
            if os.environ.get("LBAP_RUN_OUTPUT_SCHEMA")
            else None
        ),
    )

    async def _run() -> int:
        try:
            runner = AgentRunner(config, lambda: build_model(os.environ[MODEL_SPEC_ENV]))
            client = await IpcClient.connect(os.environ[SOCKET_ENV], token)
            outcomes: list[str] = []
            try:
                outcome = await run_one_task(
                    client,
                    runner,
                    os.environ[RUN_TASK_ENV],
                    os.environ.get(RUN_KEY_ENV) or None,
                )
                outcomes.append(outcome.status)
                print(json.dumps({"status": "ok", "outcome": outcome.status, "task": "env"}))
                # Serve follow-ups until the supervisor's queue is empty
                # (ADR-021): the SAME runner continues the conversation
                # via browser-use add_new_task().
                while (nxt := await client.next_task()) is not None:
                    task, key = nxt
                    outcome = await run_one_task(client, runner, task, key)
                    outcomes.append(outcome.status)
                    print(json.dumps({"status": "ok", "outcome": outcome.status, "task": "pushed"}))
                await client.shutdown()
            finally:
                await runner.close()
                await client.close()
            return 0 if all(s == "completed" for s in outcomes) else 1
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
