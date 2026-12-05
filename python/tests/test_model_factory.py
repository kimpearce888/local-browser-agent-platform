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


def test_unsloth_anthropic_dialect_spec_still_builds_openai_compatible_client():
    # Dialect only changes which inference route the worker calls later;
    # local Unsloth deployments expose an OpenAI-compatible base_url too.
    spec = (
        '{"provider":"unsloth_studio","base_url":"http://127.0.0.1:8000",'
        '"model":"unsloth/Qwen3-8B-GGUF","ctx_tokens":32768,"vision":false,'
        '"dialect":"anthropic"}'
    )
    model = build_model(spec)
    assert model.model_name == "unsloth/Qwen3-8B-GGUF"


def test_malformed_spec_is_a_typed_error():
    with pytest.raises(ModelSpecError):
        build_model('{"model": "x"}')  # base_url missing
    with pytest.raises(ModelSpecError):
        build_model("not json at all")
