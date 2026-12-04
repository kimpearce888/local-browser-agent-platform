"""Dynamic `max_context_chars` clamping (PSD §3.1, PITFALLS #6).

browser-use's stock 240_000-char context OOMs local 8k–32k models, so LBAP
queries the provider's context length and clamps with the spec formula
`int(ctx_tokens * 3.0 * 0.72)`. Mirrors `crates/agent-runtime/src/clamp.rs`.
"""

from __future__ import annotations

CONTEXT_OVERHEAD_FACTOR = 3.0
CONTEXT_SAFETY_FACTOR = 0.72
BROWSER_USE_DEFAULT_MAX_CONTEXT_CHARS = 240_000


def max_context_chars(ctx_tokens: int) -> int:
    """Clamp a model's token context to browser-use's char budget.

    Raises:
        ValueError: on non-positive token counts (fail loudly rather than
            silently crawling or OOM-ing a local model).
    """
    if ctx_tokens <= 0:
        raise ValueError(f"ctx_tokens must be positive, got {ctx_tokens!r}")
    return int(ctx_tokens * CONTEXT_OVERHEAD_FACTOR * CONTEXT_SAFETY_FACTOR)


def effective_context_chars(ctx_tokens: int | None) -> int:
    """Resolve the effective clamp, falling back to the stock default when a
    provider cannot report its context length."""
    if ctx_tokens is None:
        return BROWSER_USE_DEFAULT_MAX_CONTEXT_CHARS
    return max_context_chars(ctx_tokens)
