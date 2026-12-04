"""Tests for the dynamic context clamp (PSD formula)."""

import pytest

from host_worker.clamp import (
    BROWSER_USE_DEFAULT_MAX_CONTEXT_CHARS,
    effective_context_chars,
    max_context_chars,
)


def test_spec_formula_matches_psd_examples():
    # int(ctx_tokens * 3.0 * 0.72)
    assert max_context_chars(8_192) == 17_694
    assert max_context_chars(32_768) == 70_778
    assert max_context_chars(131_072) == 283_115


def test_small_local_models_get_proportional_budget():
    assert max_context_chars(4_096) == 8_847
    assert max_context_chars(2_048) == 4_423


def test_non_positive_tokens_fail_loudly():
    for bad in (0, -1):
        with pytest.raises(ValueError):
            max_context_chars(bad)


def test_effective_falls_back_to_stock_default():
    assert effective_context_chars(None) == BROWSER_USE_DEFAULT_MAX_CONTEXT_CHARS
    assert effective_context_chars(8_192) == 17_694
