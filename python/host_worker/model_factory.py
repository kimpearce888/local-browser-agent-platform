"""LLM construction for the host worker (PSD §3.2 local-first matrix).

The supervisor resolves the provider (Rust side, `providers.rs`) and hands
the worker a JSON spec over the session env — never raw vault secrets:
local providers need no API key (`api_key` defaults to a placeholder that
only satisfies the OpenAI client's schema).
"""

from __future__ import annotations

import json
from typing import Any

from pydantic_ai.models.openai import OpenAIChatModel
from pydantic_ai.providers.openai import OpenAIProvider


class ModelSpecError(ValueError):
    """The supervisor's LLM spec is malformed."""


def build_model(spec_json: str) -> OpenAIChatModel:
    """Build an OpenAI-compatible chat model (LM Studio / Ollama / vLLM all
    expose the OpenAI chat-completions surface)."""
    try:
        spec: dict[str, Any] = json.loads(spec_json)
    except json.JSONDecodeError as exc:
        raise ModelSpecError(f"LLM spec is not valid JSON: {exc}") from exc
    model_name = spec.get("model")
    base_url = spec.get("base_url")
    if not model_name or not isinstance(model_name, str):
        raise ModelSpecError("LLM spec requires a string 'model'")
    if not base_url or not isinstance(base_url, str):
        raise ModelSpecError("LLM spec requires a string 'base_url'")
    api_key = spec.get("api_key") or "lbap-local-placeholder"
    return OpenAIChatModel(
        model_name,
        provider=OpenAIProvider(base_url=base_url, api_key=api_key),
    )
