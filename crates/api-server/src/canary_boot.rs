//! Canary redaction boot wiring (PSD §3.4 / M3-03, ADR-035).
//!
//! At server boot the deployment's canary secret is loaded from the vault
//! (get-or-create) and the process-global redactor is installed, so every
//! run event is scrubbed before it becomes durable in SQLite. Failures are
//! LOUD, never silent: a redaction-absent boot prints a warning naming the
//! reason — PSD honesty means the missing boundary must be visible, not
//! quietly absorbed.

use std::path::PathBuf;
use std::sync::Arc;

use secrets_vault::{CanaryRedactor, SecretKind, Vault};

/// The vault file location: `LBAP_VAULT_PATH` or the XDG data root
/// (`storage::artifacts::default_store_root()` minus its `storage`
/// suffix → `<data root>/vault.bin`).
#[must_use]
pub fn default_vault_path() -> PathBuf {
    if let Ok(p) = std::env::var("LBAP_VAULT_PATH") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    let root = storage::artifacts::default_store_root();
    root.parent()
        .map(|p| p.join("vault.bin"))
        .unwrap_or_else(|| PathBuf::from("vault.bin"))
}

fn random_canary() -> String {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).expect("csprng");
    let mut out = String::with_capacity(48);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    format!("lbap-canary-{out}")
}

/// Open the vault, get-or-create `deployment-canary`, install the
/// process-global redactor. Returns a human-readable boot line on
/// success; errors bubble for the caller to print loudly.
pub fn install_canary_redaction_at(vault_path: &std::path::Path) -> Result<String, String> {
    let passphrase = std::env::var("LBAP_VAULT_PASSPHRASE").ok();
    let mut vault = Vault::open(vault_path, passphrase.as_deref()).map_err(|e| {
        format!(
            "vault open failed ({e}); canary redaction NOT installed — \
             persisted event payloads are unscrubbed"
        )
    })?;
    let canary = match vault.get_value("deployment-canary") {
        Ok(v) => String::from_utf8_lossy(&v).into_owned(),
        Err(_) => {
            let value = random_canary();
            vault
                .create(
                    "deployment-canary".into(),
                    "Deployment canary (leak detection)",
                    SecretKind::Opaque,
                    None,
                    value.clone().into_bytes(),
                )
                .map_err(|e| format!("canary create failed ({e}); redaction NOT installed"))?;
            value
        }
    };
    let redactor = CanaryRedactor::new(&[canary])
        .map_err(|e| format!("canary redactor build failed ({e}); redaction NOT installed"))?;
    let boot_line = format!(
        "canary redaction installed (backend: {}; canary id: deployment-canary)",
        vault.describe()
    );
    storage::redaction::install(Arc::clone(&redactor));
    Ok(boot_line)
}

/// Boot wrapper: install at `default_vault_path()`, loud warning on
/// failure, boot line on success.
pub fn install_canary_redaction() -> Option<String> {
    match install_canary_redaction_at(&default_vault_path()) {
        Ok(line) => Some(line),
        Err(reason) => {
            eprintln!("lbap boot warning: {reason}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boot_gets_or_creates_canary_and_installs_redactor() {
        let dir = tempfile::tempdir().expect("tmpdir");
        let path = dir.path().join("vault-boot.bin");
        let line = install_canary_redaction_at(&path).expect("boot");
        assert!(line.contains("canary redaction installed"), "{line}");
        assert!(line.contains("backend:"), "{line}");
        // The global redactor is now active: scrub catches the canary.
        let r = storage::redaction::redactor().expect("global redactor");
        let canary = vault_canary_value(&path);
        let (clean, hits) = r.redact(&format!("leak attempt: {canary}"));
        assert_eq!(hits, 1, "the boot canary must be scrubbed");
        assert!(!clean.contains(&canary));
        // Idempotent boot: same canary reused, no second record.
        let line2 = install_canary_redaction_at(&path).expect("boot 2");
        assert!(line2.contains("installed"), "{line2}");
        let mut vault = Vault::open(&path, None).expect("reopen");
        let list = vault.list().expect("list");
        assert_eq!(list.len(), 1, "get-or-create must not duplicate");
        vault.destroy().expect("cleanup");
    }

    fn vault_canary_value(path: &std::path::Path) -> String {
        let mut vault = Vault::open(path, None).expect("reopen for canary read");
        let v = vault
            .get_value("deployment-canary")
            .expect("canary record exists");
        vault.destroy().expect("cleanup");
        String::from_utf8_lossy(&v).into_owned()
    }
}
