"""M1-07 reliability-layer seams: dynamic clamp authority, Text-Only DOM
Mode, and the runner plumbing for both (ADR-017).
"""

from host_worker.agent_runner import RunnerConfig
from host_worker.clamp import (
    BROWSER_USE_DEFAULT_MAX_CONTEXT_CHARS,
    effective_context_chars,
)
from host_worker.worker import (
    MODEL_CTX_ENV,
    _env_wants_vision,
    resolve_ctx_tokens,
)


class TestResolveCtxTokens:
    def test_spec_ctx_tokens_is_authoritative(self):
        # M1-06 contract: the discovery engine writes live server metadata.
        ctx, problem = resolve_ctx_tokens(
            '{"model":"m","base_url":"http://127.0.0.1:1","ctx_tokens":8192}',
            "999999",
        )
        assert problem is None
        assert ctx == 8192, "spec wins even when an env value is also set"

    def test_env_fills_the_gap_when_server_never_advertised(self):
        ctx, problem = resolve_ctx_tokens('{"model":"m","base_url":"http://127.0.0.1:1"}', "32768")
        assert problem is None
        assert ctx == 32768

    def test_never_advertised_returns_none_not_a_lie(self):
        ctx, problem = resolve_ctx_tokens('{"model":"m","base_url":"http://127.0.0.1:1"}', None)
        assert problem is None
        assert ctx is None
        # And the clamp fallback is browser-use's stock budget.
        assert effective_context_chars(None) == BROWSER_USE_DEFAULT_MAX_CONTEXT_CHARS

    def test_invalid_values_are_problems_not_crashes(self):
        for spec, env, fragment in [
            ('{"ctx_tokens": 0}', None, "ctx_tokens"),
            ('{"ctx_tokens": true}', None, "ctx_tokens"),
            ('{"ctx_tokens": -5}', None, "ctx_tokens"),
            ('{"ctx_tokens": "8192"}', None, "ctx_tokens"),
            ("not json", None, "not valid JSON"),
            ("{}", "abc", MODEL_CTX_ENV),
            ("{}", "-3", MODEL_CTX_ENV),
        ]:
            _, problem = resolve_ctx_tokens(spec, env)
            assert problem is not None, (spec, env)
            assert fragment in problem

    def test_non_dict_spec_is_tolerated(self):
        ctx, problem = resolve_ctx_tokens("[1,2]", None)
        assert problem is None
        assert ctx is None


class TestTextOnlyDomMode:
    def test_vision_flag_drives_the_decision(self):
        assert _env_wants_vision('{"model":"m","vision":true}') is True
        assert _env_wants_vision('{"model":"m","vision":false}') is False
        assert _env_wants_vision('{"model":"m"}') is False, "safe default"
        assert _env_wants_vision("garbage") is False

    def test_runner_config_defaults_to_text_only(self):
        cfg = RunnerConfig(cdp_url="ws://127.0.0.1:1")
        assert cfg.use_vision is False


def test_clamp_matches_rust_for_discovered_ctx():
    # Parity with crates/agent-runtime discovery tests: 8192 tokens →
    # int(8192 * 3.0 * 0.72). Both sides must agree on the SAME number.
    ctx, _ = resolve_ctx_tokens(
        '{"model":"m","base_url":"http://127.0.0.1:1","ctx_tokens":8192}', None
    )
    assert effective_context_chars(ctx) == int(8192 * 3.0 * 0.72) == 17694
