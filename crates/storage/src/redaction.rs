//! Process-global canary redaction hook (PSD §3.4 / M3-03, ADR-035).
//!
//! The canary is a per-deployment property (set once at boot from the
//! vault's canary secret), so a process-global slot is the honest home:
//! EVERY persistence path that goes through [`super::events`] is scrubbed
//! before bytes reach SQLite, and a leak ATTEMPT is observable via the
//! redactor's hit counter even when the value itself never persists.
//!
//! Boot wiring (main / MCP CLI) installs the redactor after opening the
//! vault; surfaces beyond run events (logs, HAR, support bundles) route
//! through the same [`install`]/[`redactor`] pair as they land.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

// Re-export: `install`/`redactor` expose this type, so callers of the
// redaction API must be able to name it without depending on the vault.
pub use secrets_vault::CanaryRedactor;

static GLOBAL: OnceLock<RwLock<Option<Arc<CanaryRedactor>>>> = OnceLock::new();
static INSTALLS: AtomicUsize = AtomicUsize::new(0);

fn slot() -> &'static RwLock<Option<Arc<CanaryRedactor>>> {
    GLOBAL.get_or_init(|| RwLock::new(None))
}

/// Install (or replace) the process-wide redactor. Re-installing resets
/// nothing: the hit counter belongs to the redactor instance itself.
pub fn install(redactor: Arc<CanaryRedactor>) {
    INSTALLS.fetch_add(1, Ordering::SeqCst);
    let mut guard = slot()
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = Some(redactor);
}

/// The active redactor, if installed.
pub fn redactor() -> Option<Arc<CanaryRedactor>> {
    slot()
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// How many times a redactor was installed (boot-sequence observability).
pub fn install_count() -> usize {
    INSTALLS.load(Ordering::SeqCst)
}

/// Scrub text through the global redactor. Returns the (possibly
/// unchanged) text and the number of hits; `None` redactor = passthrough
/// (0 hits) so tests and early boot never panic on absence.
pub fn scrub(text: &str) -> (String, usize) {
    match redactor() {
        Some(r) => r.redact(text),
        None => (text.to_string(), 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_replace_and_scrub_round_trip() {
        // No redactor installed yet (or an earlier test's one — either way
        // the canary below must not collide with other tests' needles).
        let canary = format!("lbap-canary-e2e-{}", std::process::id());
        let r = CanaryRedactor::new(std::slice::from_ref(&canary)).expect("redactor");
        install(Arc::clone(&r));
        assert!(install_count() >= 1);
        let (clean, hits) = scrub(&format!("payload with {canary} inside"));
        assert_eq!(hits, 1);
        assert!(!clean.contains(&canary), "{clean}");
        // Replace the global; the old redactor's counter keeps counting.
        let r2 = CanaryRedactor::new(&[format!("other-{}", std::process::id())]).expect("r2");
        install(r2);
        let (clean2, hits2) = scrub(&format!("payload with {canary} again"));
        assert_eq!(hits2, 0, "new redactor does not know the old canary");
        assert!(clean2.contains(&canary), "{clean2}");
    }
}
