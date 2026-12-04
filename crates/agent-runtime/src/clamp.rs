//! Dynamic `max_context_chars` clamping (PSD §3.1, PITFALLS #6).
//!
//! browser-use's default 240_000-char context OOMs local 8k–32k models, so
//! LBAP queries the loaded model's context tokens and clamps with the spec
//! formula `int(ctx_tokens * 3.0 * 0.72)`.

/// Chars-per-token expansion factor assumed for agent context payloads.
pub const CONTEXT_OVERHEAD_FACTOR: f64 = 3.0;

/// Safety margin (72%) leaving room for the completion itself.
pub const CONTEXT_SAFETY_FACTOR: f64 = 0.72;

/// browser-use's stock default; used only when a provider cannot report its
/// context length (and always surfaced to the user in diagnostics).
pub const BROWSER_USE_DEFAULT_MAX_CONTEXT_CHARS: u64 = 240_000;

/// Clamp `ctx_tokens` to the spec formula. Errors on non-positive input —
/// silently guessing would OOM or crawl, both worse than failing loudly.
pub fn max_context_chars(ctx_tokens: u64) -> Result<u64, ClampedContextError> {
    if ctx_tokens == 0 {
        return Err(ClampedContextError::NonPositiveTokens);
    }
    let raw = ctx_tokens as f64 * CONTEXT_OVERHEAD_FACTOR * CONTEXT_SAFETY_FACTOR;
    Ok(raw.floor() as u64)
}

/// Resolve the effective clamp for a provider that reports tokens, falling
/// back to the stock default when the provider exposes no context metadata.
#[must_use]
pub fn effective_context_chars(ctx_tokens: Option<u64>) -> u64 {
    ctx_tokens
        .and_then(|t| max_context_chars(t).ok())
        .unwrap_or(BROWSER_USE_DEFAULT_MAX_CONTEXT_CHARS)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ClampedContextError {
    #[error("provider reported non-positive context tokens")]
    NonPositiveTokens,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_formula_matches_psd_examples() {
        // 8k model: 8192 * 3.0 * 0.72 = 17694.72 -> 17694
        assert_eq!(max_context_chars(8_192).unwrap(), 17_694);
        // 32k model: 32768 * 2.16 = 70778.88 -> 70778
        assert_eq!(max_context_chars(32_768).unwrap(), 70_778);
        // 128k model: 131072 * 2.16 = 283115.52 -> 283115
        assert_eq!(max_context_chars(131_072).unwrap(), 283_115);
    }

    #[test]
    fn non_positive_tokens_error() {
        assert_eq!(
            max_context_chars(0),
            Err(ClampedContextError::NonPositiveTokens)
        );
    }

    #[test]
    fn effective_context_falls_back_to_stock_default() {
        assert_eq!(effective_context_chars(None), 240_000);
        assert_eq!(effective_context_chars(Some(8_192)), 17_694);
    }

    #[test]
    fn clamps_keep_local_models_safe() {
        // A 4096-token toy model must produce a modest clamp, never the 240k stock value.
        assert_eq!(effective_context_chars(Some(4_096)), 8_847);
    }
}
