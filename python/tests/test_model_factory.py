"""Parity test: the exact `LBAP_MODEL_SPEC_JSON` shape the Rust discovery
engine resolves (`ResolvedModelSpec::to_worker_json`, ADR-016) must build a
real Pydantic AI model through the worker factory — cross-language contract.
"""

import pytest

from host_worker.model_factory import ModelSpecError, build_model

# Copied from crates/agent-runtime/src/discovery.rs
# resolve_spec_defaults_and_overrides_and_worker_contract.
RUST_RESOLVED_SPEC = (
    '{"provider":"ollama","base_url":"http://localhost:11434",'
    '"model":"deepseek-r1:latest","ctx_tokens":8192,"vision":true,'
    '"dialect":"openai"}'
)


def test_rust_resolved_spec_builds_a_real_model():
    model = build_model(RUST_RESOLVED_SPEC)
    assert type(model).__name__ == "OpenAIChatModel"
    assert model.model_name == "deepseek-r1:latest"


def test_anthropic_dialect_builds_an_anthropic_client():
    # M10-02: `dialect: "anthropic"` now SWITCHES the client (Anthropic
    # Messages surface) — e.g. Unsloth Studio's Anthropic-compatible
    # endpoint or a remote Anthropic deployment behind the egress gateway.
    spec = (
        '{"provider":"unsloth_studio","base_url":"http://127.0.0.1:8000",'
        '"model":"unsloth/Qwen3-8B-GGUF","ctx_tokens":32768,"vision":false,'
        '"dialect":"anthropic"}'
    )
    model = build_model(spec)
    assert type(model).__name__ == "AnthropicModel"
    assert model.model_name == "unsloth/Qwen3-8B-GGUF"


def test_unsloth_openai_dialect_builds_openai_client():
    # The default dialect stays OpenAI chat-completions (local-first).
    spec = (
        '{"provider":"unsloth","base_url":"https://api.unsloth.studio/v1",'
        '"model":"unsloth/Qwen3-8B","api_key":"sk-unsloth-test",'
        '"dialect":"openai"}'
    )
    model = build_model(spec)
    assert type(model).__name__ == "OpenAIChatModel"


def test_unknown_dialect_is_a_typed_error():
    with pytest.raises(ModelSpecError):
        build_model(
            '{"model":"m","base_url":"http://127.0.0.1:1/v1","dialect":"gemini"}'
        )


def test_malformed_spec_is_a_typed_error():
    with pytest.raises(ModelSpecError):
        build_model('{"model": "x"}')  # base_url missing
    with pytest.raises(ModelSpecError):
        build_model("not json at all")
