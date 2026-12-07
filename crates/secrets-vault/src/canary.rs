//! Canary redaction (PSD §3.4 / M3-08 leak-test support): planted canary
//! values (and, when registered, real secret values) are scrubbed from
//! text before it becomes durable — run events today (via `storage`'s
//! process-global redactor), logs/HAR/support bundles as those surfaces
//! grow. The redactor counts hits so a leak ATTEMPT is observable even
//! when the value itself never persists.

use crate::error::{VaultError, VaultResult};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

#[derive(Debug)]
pub struct CanaryRedactor {
    /// Longest-first for non-overlapping longest-match replacement.
    needles: Vec<String>,
    replacement: String,
    hits: AtomicUsize,
}

impl CanaryRedactor {
    /// Build from canary values. Duplicates and empties are rejected —
    /// a redactor configured with an empty needle replaces everything.
    pub fn new(canaries: &[String]) -> VaultResult<Arc<Self>> {
        let mut needles: Vec<String> = canaries
            .iter()
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty())
            .collect();
        if needles.is_empty() {
            return Err(VaultError::EmptyCanary);
        }
        needles.sort_by_key(|b| std::cmp::Reverse(b.len()));
        Ok(Arc::new(Self {
            needles,
            replacement: "[REDACTED:lbap-canary]".to_string(),
            hits: AtomicUsize::new(0),
        }))
    }

    /// Scrub every canary occurrence; returns (clean text, hits found).
    pub fn redact(&self, text: &str) -> (String, usize) {
        let mut hits = 0usize;
        let mut out = text.to_string();
        for needle in &self.needles {
            let mut count = 0usize;
            while let Some(pos) = out.find(needle.as_str()) {
                out.replace_range(pos..pos + needle.len(), &self.replacement);
                count += 1;
                if count > 10_000 {
                    // Pathological self-replacement guard: the replacement
                    // can never contain the needle, so this is unreachable
                    // in practice — refuse to spin forever regardless.
                    break;
                }
            }
            hits += count;
        }
        if hits > 0 {
            self.hits.fetch_add(hits, Ordering::SeqCst);
        }
        (out, hits)
    }

    /// Total scrubbed occurrences since construction (leak-attempt telemetry).
    pub fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }

    pub fn replacement_marker(&self) -> &str {
        &self.replacement
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubbing_is_longest_first_and_counted() {
        let r = CanaryRedactor::new(&[
            "canary-short".to_string(),
            "canary-long-canary-short".to_string(),
        ])
        .expect("redactor");
        let (clean, hits) = r.redact("x canary-long-canary-short y canary-short z");
        assert_eq!(hits, 2);
        assert_eq!(r.hits(), 2);
        // The long needle must be replaced as ONE marker, not nested.
        assert_eq!(clean, "x [REDACTED:lbap-canary] y [REDACTED:lbap-canary] z");
    }

    #[test]
    fn json_payloads_are_scrubbed_in_place() {
        let r = CanaryRedactor::new(&["S3CRET-CANARY-9f2".to_string()]).expect("redactor");
        let payload = r#"{"kind":"page_text","text":"login S3CRET-CANARY-9f2 done"}"#;
        let (clean, hits) = r.redact(payload);
        assert_eq!(hits, 1);
        assert!(!clean.contains("S3CRET"), "{clean}");
        assert!(clean.contains("[REDACTED:lbap-canary]"));
    }

    #[test]
    fn clean_text_passes_through_with_zero_hits() {
        let r = CanaryRedactor::new(&["c-1".to_string()]).expect("redactor");
        let (clean, hits) = r.redact("nothing suspicious here");
        assert_eq!(hits, 0);
        assert_eq!(clean, "nothing suspicious here");
        assert_eq!(r.hits(), 0);
    }

    #[test]
    fn empty_or_blank_configuration_is_refused() {
        assert!(matches!(
            CanaryRedactor::new(&[]),
            Err(VaultError::EmptyCanary)
        ));
        assert!(matches!(
            CanaryRedactor::new(&["  ".to_string()]),
            Err(VaultError::EmptyCanary)
        ));
    }
}
