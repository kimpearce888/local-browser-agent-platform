"""LLM construction for the host worker (PSD §3.2 local-first matrix).

The supervisor resolves the provider (Rust side, runner::resolve_provider)
and hands the worker a JSON spec over the session env — the resolved spec
never carries a raw vault secret in plaintext env beyond what the provider
needs (unsloth: the sealed key is delivered as the Bearer). Dialect:
`openai` (LM Studio / Ollama / vLLM / Unsloth's OpenAI surface) or
`anthropic` (Anthropic Messages dialect endpoints).
"""

from __future__ import annotations

import json
from typing import Any

from pydantic_ai.models.anthropic import AnthropicModel
from pydantic_ai.models.openai import OpenAIChatModel
from pydantic_ai.providers.anthropic import AnthropicProvider
from pydantic_ai.providers.openai import OpenAIProvider


class ModelSpecError(ValueError):
    """The supervisor's LLM spec is malformed."""


def build_model(spec_json: str) -> Any:
    """Build a chat model per the supervisor's resolved spec.

    dialect `openai` (default) → OpenAIChatModel over the OpenAI
    chat-completions surface; `anthropic` → AnthropicModel over the
    Anthropic Messages surface. Local providers need no API key
    (`api_key` defaults to a placeholder that only satisfies the client
    schema); remote providers receive the vault-sealed key.
    """
    try:
        spec: dict[str, Any] = json.loads(spec_json)
    except json.JSONDecodeError as exc:
        raise ModelSpecError(f"LLM spec is not valid JSON: {exc}") from exc
    model_name = spec.get("model")
    base_url = spec.get("base_url")
    if not model_name or not isinstance(model_name, str):
        raise ModelSpecError("LLM spec requires a string 'model'")
    if not isinstance(base_url, str):
        raise ModelSpecError("LLM spec requires a string 'base_url'")
    dialect = spec.get("dialect") or "openai"
    api_key = spec.get("api_key") or "lbap-local-placeholder"
    if dialect == "anthropic":
        if not base_url:
            raise ModelSpecError("anthropic dialect requires a 'base_url'")
        return AnthropicModel(
            model_name,
            provider=AnthropicProvider(base_url=base_url, api_key=api_key),
        )
    if dialect != "openai":
        raise ModelSpecError(f"dialect must be openai|anthropic, got {dialect!r}")
    if not base_url:
        raise ModelSpecError("openai dialect requires a 'base_url'")
    return OpenAIChatModel(
        model_name,
        provider=OpenAIProvider(base_url=base_url, api_key=api_key),
    )
