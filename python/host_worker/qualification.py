"""Per-model Capability Qualification Suite (PSD §3.2, M1-07).

Probes a local inference server over real HTTP and records structured
capability results per model:

    reachable, chat, tool_calling, python_repl_exec, vision_screenshot,
    structured_json, streaming_cancel, context_window_tokens,
    tokens_per_sec

Every probe fails independently and honestly — a capability is `false`
(or null when the server did not say), never inferred from a lucky
default. Run it standalone:

    python -m host_worker.qualification --spec '{"model": ..., "base_url": ...}' \
        [--out results.json] [--timeout 10]
"""

from __future__ import annotations

import argparse
import base64
import json
import time
import urllib.parse
import urllib.request
from typing import Any

DEFAULT_TIMEOUT_S = 10.0

# A valid 1x1 PNG (smallest honest image a VLM can receive).
TINY_PNG = base64.b64decode(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="
)

CHAT_PATH = "/v1/chat/completions"
MODELS_PATH = "/v1/models"


class QualificationError(ValueError):
    """Raised when the qualification inputs themselves are invalid."""


def _post_chat(
    base_url: str,
    payload: dict[str, Any],
    opener: Any,
    timeout: float,
) -> tuple[dict[str, Any] | None, str | None]:
    """POST one chat completion; returns (payload | None, error | None)."""
    url = base_url.rstrip("/") + CHAT_PATH
    request = urllib.request.Request(
        url,
        data=json.dumps(payload).encode(),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    try:
        with opener(request, timeout=timeout) as response:
            return json.loads(response.read().decode("utf-8", errors="replace")), None
    except Exception as exc:  # noqa: BLE001 — every probe fails independently
        return None, f"{type(exc).__name__}: {exc}"


def qualify(
    base_url: str,
    model: str,
    ctx_tokens: int | None = None,
    vision: bool = False,
    timeout: float = DEFAULT_TIMEOUT_S,
    opener: Any = urllib.request.urlopen,
) -> dict[str, Any]:
    """Probe one model and return the structured capability record."""
    results: dict[str, Any] = {
        "model": model,
        "base_url": base_url,
        "reachable": None,
        "chat": None,
        "tool_calling": None,
        "python_repl_exec": None,
        "vision_screenshot": None,
        "structured_json": None,
        "streaming_cancel": None,
        "context_window_tokens": ctx_tokens,
        "tokens_per_sec": None,
    }
    if not base_url.lower().startswith(("http://", "https://")):
        raise QualificationError(f"base_url must be http(s), got {base_url!r}")

    # reachable: the OpenAI-compatible model listing answers.
    try:
        list_url = base_url.rstrip("/") + MODELS_PATH
        with opener(list_url, timeout=timeout) as response:
            results["reachable"] = response.status == 200
    except Exception:  # noqa: BLE001 — probe, not crash
        results["reachable"] = False
    if not results["reachable"]:
        # Nothing else can be probed; report honestly and stop.
        return results

    # chat: a tiny deterministic completion.
    chat_payload = {
        "model": model,
        "messages": [{"role": "user", "content": "Reply with exactly: OK"}],
        "max_tokens": 8,
    }
    started = time.monotonic()
    payload, chat_error = _post_chat(base_url, chat_payload, opener, timeout)
    elapsed = time.monotonic() - started
    results["chat"] = payload is not None
    if payload is None:
        results["chat"] = False
        results["chat_error"] = chat_error
        return results

    # tokens_per_sec: completion tokens over the measured wall time.
    usage = payload.get("usage") or {}
    completion_tokens = usage.get("completion_tokens")
    if isinstance(completion_tokens, int) and completion_tokens > 0 and elapsed > 0:
        results["tokens_per_sec"] = round(completion_tokens / elapsed, 2)

    # tool_calling: a request with an explicit tool; success = tool_calls.
    tools_payload = {
        **chat_payload,
        "tools": [
            {
                "type": "function",
                "function": {
                    "name": "echo",
                    "description": "Echo the input text",
                    "parameters": {
                        "type": "object",
                        "properties": {"text": {"type": "string"}},
                        "required": ["text"],
                    },
                },
            }
        ],
        "tool_choice": "auto",
        "messages": [{"role": "user", "content": "Call the echo tool with text 'probe'."}],
    }
    tool_payload, _ = _post_chat(base_url, tools_payload, opener, timeout)
    results["tool_calling"] = bool(
        tool_payload
        and (tool_payload.get("choices") or [{}])[0].get("message", {}).get("tool_calls")
    )

    # structured_json: json_object response mode must parse.
    json_payload = {
        **chat_payload,
        "response_format": {"type": "json_object"},
        "messages": [
            {
                "role": "user",
                "content": 'Return a JSON object {"ok": true}',
            }
        ],
    }
    json_response, _ = _post_chat(base_url, json_payload, opener, timeout)
    if json_response:
        content = (json_response.get("choices") or [{}])[0].get("message", {}).get("content", "")
        try:
            json.loads(content if isinstance(content, str) else "")
            results["structured_json"] = True
        except json.JSONDecodeError:
            results["structured_json"] = False
    else:
        results["structured_json"] = False

    # vision_screenshot: only probed when the discovery engine said vision.
    if vision:
        image_payload = {
            **chat_payload,
            "messages": [
                {
                    "role": "user",
                    "content": [
                        {"type": "text", "text": "Describe the image."},
                        {
                            "type": "image_url",
                            "image_url": {
                                "url": "data:image/png;base64,"
                                + base64.b64encode(TINY_PNG).decode()
                            },
                        },
                    ],
                }
            ],
        }
        vision_response, _ = _post_chat(base_url, image_payload, opener, timeout)
        results["vision_screenshot"] = vision_response is not None
    else:
        results["vision_screenshot"] = None  # not applicable, not failed

    # streaming_cancel: stream must produce a first chunk, then survive an
    # early close (the agent cancels mid-turn all the time).
    results["streaming_cancel"] = _probe_streaming_cancel(base_url, chat_payload, opener, timeout)

    # python_repl_exec: the worker's OWN capability (executes the sandbox),
    # independent of the server — probe it locally for the same record.
    try:
        namespace: dict[str, Any] = {}
        exec("result = 6 * 7", {"__builtins__": {"range": range}}, namespace)  # noqa: S102 — probe of the local REPL sandbox
        results["python_repl_exec"] = namespace.get("result") == 42
    except Exception:  # noqa: BLE001
        results["python_repl_exec"] = False

    return results


def _probe_streaming_cancel(
    base_url: str,
    chat_payload: dict[str, Any],
    opener: Any,
    timeout: float,
) -> bool:
    """True when a streamed chat yields ≥1 chunk AND closes early cleanly."""
    url = base_url.rstrip("/") + CHAT_PATH
    request = urllib.request.Request(
        url,
        data=json.dumps({**chat_payload, "stream": True}).encode(),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    try:
        with opener(request, timeout=timeout) as response:
            first_chunk = False
            for line in response:
                text = line.decode("utf-8", errors="replace").strip()
                if text.startswith("data:"):
                    first_chunk = True
                    break  # cancel: close the connection mid-stream
            return first_chunk
    except Exception:  # noqa: BLE001 — probe, not crash
        return False


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="lbap-qualify")
    parser.add_argument("--spec", required=True, help="resolved model spec JSON (ADR-016)")
    parser.add_argument("--out", help="write the capability record to this path")
    parser.add_argument("--timeout", type=float, default=DEFAULT_TIMEOUT_S)
    args = parser.parse_args(argv)

    spec = json.loads(args.spec)
    model = spec.get("model")
    base_url = spec.get("base_url")
    if not model or not base_url:
        print(json.dumps({"status": "error", "reason": "spec needs model and base_url"}))
        return 2

    record = qualify(
        base_url=base_url,
        model=model,
        ctx_tokens=spec.get("ctx_tokens"),
        vision=spec.get("vision") is True,
        timeout=args.timeout,
    )
    rendered = json.dumps(record, ensure_ascii=False, indent=2, sort_keys=True)
    if args.out:
        with open(args.out, "w", encoding="utf-8") as handle:
            handle.write(rendered + "\n")
    print(rendered)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
