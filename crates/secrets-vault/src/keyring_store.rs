//! OS-keyring store (PSD §3.4 primary backend): kernel keyutils via the
//! `keyring` crate's `linux-native` feature — no dbus / secret-service
//! needed, works in headless containers and CI.
//!
//! Availability is PROBED, never assumed: `probe()` performs a real
//! set/get/delete round-trip on a dedicated probe entry. Vault selection
//! ([`crate::vault::Vault::open`]) falls back to the encrypted file only
//! when the probe fails.

use crate::error::{VaultError, VaultResult};
use crate::record::{BlobRecord, SecretRecord};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const SERVICE: &str = "lbap.v5";

/// Serialized record map carried in ONE keyring entry (`service=lbap.v5`,
/// `account=<vault scope>`). Keyring entry size limits are per-entry
/// (keyutils: generous, ~32 KiB) — one entry per scope keeps the count
/// of OS-visible items small and deletion trivial.
#[derive(Debug, Serialize, Deserialize, Default)]
pub(crate) struct KeyringBlob {
    pub records: BTreeMap<String, BlobRecord>,
}

pub struct KeyringStore {
    account: String,
}

impl KeyringStore {
    pub fn new(scope: &str) -> Self {
        Self {
            account: format!("vault.{scope}"),
        }
    }

    fn entry(&self) -> Result<keyring::Entry, VaultError> {
        keyring::Entry::new(SERVICE, &self.account)
            .map_err(|e| VaultError::KeyringUnavailable(e.to_string()))
    }

    /// REAL availability probe: set → get → compare → delete. A backend
    /// that cannot complete the round-trip does not count.
    pub fn probe() -> VaultResult<()> {
        let entry = keyring::Entry::new(SERVICE, "probe.availability")
            .map_err(|e| VaultError::KeyringUnavailable(e.to_string()))?;
        const PROBE: &str = "lbap-probe-3f7a";
        entry
            .set_password(PROBE)
            .map_err(|e| VaultError::KeyringUnavailable(format!("probe set: {e}")))?;
        let got = entry
            .get_password()
            .map_err(|e| VaultError::KeyringUnavailable(format!("probe get: {e}")))?;
        let deleted = entry.delete_credential().is_ok();
        if got != PROBE {
            return Err(VaultError::KeyringUnavailable(
                "probe round-trip returned a different value".into(),
            ));
        }
        if !deleted {
            return Err(VaultError::KeyringUnavailable("probe delete failed".into()));
        }
        Ok(())
    }

    fn load_raw(&self) -> VaultResult<KeyringBlob> {
        let entry = self.entry()?;
        let json = match entry.get_password() {
            Ok(json) => json,
            // A missing entry IS the empty vault (first create must not
            // hit NotFound).
            Err(keyring::Error::NoEntry) => return Ok(KeyringBlob::default()),
            Err(other) => return Err(VaultError::KeyringUnavailable(other.to_string())),
        };
        serde_json::from_str(&json).map_err(|e| VaultError::BlobCorrupt(e.to_string()))
    }

    fn save_raw(&self, blob: &KeyringBlob) -> VaultResult<()> {
        let entry = self.entry()?;
        let json = serde_json::to_string(blob)
            .map_err(|e| VaultError::Other(format!("blob serialize: {e}")))?;
        match entry.set_password(&json) {
            Ok(()) => Ok(()),
            Err(keyring::Error::NoEntry) => entry
                .set_password(&json)
                .map_err(|e| VaultError::KeyringUnavailable(e.to_string())),
            Err(other) => Err(VaultError::KeyringUnavailable(other.to_string())),
        }
    }

    pub fn load_records(&self) -> VaultResult<Vec<SecretRecord>> {
        let blob = self.load_raw()?;
        blob.records
            .into_iter()
            .map(|(id, b)| SecretRecord::from_blob(id, b))
            .collect()
    }

    pub fn save_records(&mut self, records: Vec<SecretRecord>) -> VaultResult<()> {
        let mut blob = KeyringBlob::default();
        for rec in records {
            blob.records.insert(rec.id.clone(), rec.to_blob());
        }
        self.save_raw(&blob)
    }

    /// Best-effort wipe of the whole scope entry.
    pub fn destroy(&self) -> VaultResult<()> {
        let entry = self.entry()?;
        entry
            .delete_credential()
            .map_err(|e| VaultError::KeyringUnavailable(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::SecretKind;

    #[test]
    fn probe_is_honest_and_store_roundtrips_when_available() {
        match KeyringStore::probe() {
            Ok(()) => {
                // Backend available: exercise the real store round-trip.
                let mut store = KeyringStore::new("test-scope");
                let rec = SecretRecord::new(
                    "kr1".into(),
                    "keyring test".into(),
                    SecretKind::Credential,
                    Some("Example.org"),
                    b"kr-value-1234".to_vec(),
                )
                .expect("record");
                store.save_records(vec![rec]).expect("save");
                let records = store.load_records().expect("load");
                assert_eq!(records.len(), 1);
                assert_eq!(records[0].value_as_string(), "kr-value-1234");
                assert_eq!(records[0].domain_binding.as_deref(), Some("example.org"));
                store.destroy().expect("destroy");
                let after = store.load_records().expect("empty after destroy");
                assert!(after.is_empty(), "{after:?}");
            }
            Err(reason) => {
                // Backend unavailable in this environment: the probe must
                // SAY so — silent fallback would hide the actual boundary.
                eprintln!("keyring probe honestly unavailable here: {reason}");
            }
        }
    }
}
