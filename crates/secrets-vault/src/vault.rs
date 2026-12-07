//! The facade: pick the strongest available backend (OS keyring probed
//! with a REAL round-trip first, encrypted file fallback), refuse the
//! file fallback without a passphrase, and expose value-free metadata
//! plus value-bearing accessors that the fill broker (M3-03b) will use.

use std::path::PathBuf;
use zeroize::Zeroizing;

use crate::error::{VaultError, VaultResult};
use crate::file_vault::{FileVault, VaultBlob};
use crate::keyring_store::KeyringStore;
use crate::record::{SecretKind, SecretMetadata, SecretRecord};
use crate::totp::{self, TotpAlgo};

#[derive(Debug)]
pub enum VaultBackend {
    /// OS keyring (kernel keyutils). The probe passed end-to-end.
    Keyring,
    /// Argon2id + XChaCha20-Poly1305 file at the given path.
    EncryptedFile(PathBuf),
}

impl std::fmt::Display for VaultBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Keyring => write!(f, "os-keyring"),
            Self::EncryptedFile(p) => write!(f, "encrypted-file({})", p.display()),
        }
    }
}

enum Inner {
    Keyring(KeyringStore),
    File(FileVault, String),
}

pub struct Vault {
    backend: VaultBackend,
    inner: Inner,
}

impl std::fmt::Debug for Vault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Vault")
            .field("backend", &self.backend)
            .field("inner", &"<redacted>")
            .finish()
    }
}

impl Vault {
    /// Open with explicit backend choice: try the keyring probe; on
    /// failure use the encrypted file at `file_path`, which REQUIRES a
    /// non-empty passphrase (env `LBAP_VAULT_PASSPHRASE` upstream).
    pub fn open(file_path: impl Into<PathBuf>, passphrase: Option<&str>) -> VaultResult<Self> {
        let path = file_path.into();
        if KeyringStore::probe().is_ok() {
            // Scope from the file stem: distinct vault paths map to
            // distinct keyring scopes (no cross-vault collisions, no
            // single shared 'default' entry accumulating everything).
            let scope = path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "default".to_string());
            return Ok(Self {
                backend: VaultBackend::Keyring,
                inner: Inner::Keyring(KeyringStore::new(&scope)),
            });
        }
        let passphrase = passphrase
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .ok_or(VaultError::PassphraseRequired)?;
        // Re-seal on open if the file does not exist yet (lazy creation),
        // so the first `load` cannot surprise the caller with NotFound.
        let fv = FileVault::new(&path);
        if !path.exists() {
            fv.save(passphrase, &VaultBlob::default())?;
        }
        fv.load(passphrase)?; // fail fast on a wrong passphrase
        Ok(Self {
            backend: VaultBackend::EncryptedFile(path),
            inner: Inner::File(fv, passphrase.to_string()),
        })
    }

    pub fn backend(&self) -> &VaultBackend {
        &self.backend
    }

    /// Which backend was actually chosen — surfaced for diagnostics and
    /// the support bundle; deployments must SEE the security boundary.
    pub fn describe(&self) -> String {
        self.backend.to_string()
    }

    fn records(&self) -> VaultResult<Vec<SecretRecord>> {
        match &self.inner {
            Inner::Keyring(store) => store.load_records(),
            Inner::File(fv, pw) => {
                let blob = fv.load(pw)?;
                blob.records
                    .into_iter()
                    .map(|(id, b)| SecretRecord::from_blob(id, b))
                    .collect()
            }
        }
    }

    fn persist(&mut self, records: Vec<SecretRecord>) -> VaultResult<()> {
        match &mut self.inner {
            Inner::Keyring(store) => store.save_records(records),
            Inner::File(fv, pw) => {
                let mut blob = VaultBlob::default();
                for rec in records {
                    blob.records.insert(rec.id.clone(), rec.to_blob());
                }
                fv.save(pw, &blob)
            }
        }
    }

    /// Create a record. IDs are caller-supplied (uuid v7 upstream).
    pub fn create(
        &mut self,
        id: String,
        name: &str,
        kind: SecretKind,
        domain_binding: Option<&str>,
        value: impl Into<Zeroizing<Vec<u8>>>,
    ) -> VaultResult<SecretMetadata> {
        if name.trim().is_empty() {
            return Err(VaultError::Other("secret name must not be empty".into()));
        }
        let mut records = self.records()?;
        if records.iter().any(|r| r.id == id || r.name == name.trim()) {
            return Err(VaultError::Other(format!("secret '{name}' already exists")));
        }
        let rec = SecretRecord::new(id, name.to_string(), kind, domain_binding, value)?;
        let meta = rec.metadata();
        records.push(rec);
        self.persist(records)?;
        Ok(meta)
    }

    /// Wipe the whole backend scope: keyring entry deleted (file vault:
    /// file removed). Used by account teardown and by tests for hygiene.
    pub fn destroy(&mut self) -> VaultResult<()> {
        match &self.inner {
            Inner::Keyring(store) => store.destroy(),
            Inner::File(fv, _) => {
                let path = fv.path().to_path_buf();
                match std::fs::remove_file(&path) {
                    Ok(()) => Ok(()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    Err(e) => Err(VaultError::Io {
                        path: path.display().to_string(),
                        source: e,
                    }),
                }
            }
        }
    }

    /// Value-bearing access (fill broker / TOTP only — NEVER serialized
    /// into API responses or logs). Returned in `Zeroizing` so a dropped
    /// buffer is wiped even when the caller forgets.
    pub fn get_value(&self, id: &str) -> VaultResult<Zeroizing<Vec<u8>>> {
        let rec = self
            .records()?
            .into_iter()
            .find(|r| r.id == id)
            .ok_or_else(|| VaultError::NotFound(id.to_string()))?;
        Ok(rec.into_value())
    }

    /// Value + binding in one load for the domain-bound fill broker.
    pub fn get_for_domain(
        &self,
        id: &str,
        host: &str,
    ) -> VaultResult<(Zeroizing<Vec<u8>>, String)> {
        let rec = self
            .records()?
            .into_iter()
            .find(|r| r.id == id)
            .ok_or_else(|| VaultError::NotFound(id.to_string()))?;
        let binding = rec
            .domain_binding
            .clone()
            .ok_or_else(|| VaultError::Other(format!("secret '{id}' has no domain binding")))?;
        let host_norm = crate::record::validate_domain_binding(host)?;
        // Registrable-domain semantics: exact host or any subdomain.
        let allowed = host_norm == binding || host_norm.ends_with(&format!(".{binding}"));
        if !allowed {
            return Err(VaultError::Other(format!(
                "domain-bound refusal: secret '{id}' is bound to '{binding}', requested for '{host_norm}'"
            )));
        }
        Ok((rec.into_value(), binding))
    }

    /// Delete by id; `true` when a record was actually removed.
    pub fn delete(&mut self, id: &str) -> VaultResult<bool> {
        let mut records = self.records()?;
        let before = records.len();
        records.retain(|r| r.id != id);
        if records.len() == before {
            return Ok(false);
        }
        self.persist(records)?;
        Ok(true)
    }

    /// Metadata only — this is the list/audit surface, value-free.
    pub fn list(&self) -> VaultResult<Vec<SecretMetadata>> {
        Ok(self.records()?.into_iter().map(|r| r.metadata()).collect())
    }

    /// TOTP convenience for `Totp` records: load value (base32 seed),
    /// decode, compute at the configured algo/digits/period.
    pub fn totp_code(
        &self,
        id: &str,
        time_secs: u64,
        period: u64,
        digits: u32,
        algo: TotpAlgo,
    ) -> VaultResult<String> {
        let seed = self.get_value(id)?;
        let raw = totp::base32_decode(&String::from_utf8_lossy(&seed))?;
        totp::totp_at(&raw, time_secs, period, digits, algo)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_test_vault(tag: &str) -> Vault {
        let dir = tempfile::tempdir().expect("tmpdir");
        let path = dir.path().join(format!("vault-{tag}.bin"));
        // Keep the dir alive by leaking: test-only.
        std::mem::forget(dir);
        Vault::open(path, Some("test-passphrase-do-not-use")).expect("vault")
    }

    #[test]
    fn create_list_delete_lifecycle_is_value_free_on_metadata() {
        let mut vault = open_test_vault("lifecycle");
        eprintln!("backend: {}", vault.describe());
        let meta = vault
            .create(
                "s-1".into(),
                "GitHub login",
                SecretKind::Credential,
                Some("GitHub.com"),
                b"gh-canary-1122334455".to_vec(),
            )
            .expect("create");
        assert_eq!(meta.id, "s-1");
        assert_eq!(meta.domain_binding.as_deref(), Some("github.com"));
        // Metadata list never carries the value.
        let list = vault.list().expect("list");
        assert_eq!(list.len(), 1);
        let json = serde_json::to_string(&list).expect("list json");
        assert!(!json.contains("gh-canary"), "{json}");
        // Value access works.
        assert_eq!(
            vault.get_value("s-1").expect("value").as_slice(),
            b"gh-canary-1122334455"
        );
        // Duplicate name refused.
        assert!(vault
            .create(
                "s-2".into(),
                "GitHub login",
                SecretKind::Opaque,
                None,
                b"x".to_vec()
            )
            .is_err());
        // Delete.
        assert!(vault.delete("s-1").expect("delete"));
        assert!(!vault.delete("s-1").expect("delete again"));
        assert!(matches!(
            vault.get_value("s-1"),
            Err(VaultError::NotFound(_))
        ));
        vault.destroy().expect("destroy scope");
    }

    #[test]
    fn domain_bound_access_enforces_binding() {
        let mut vault = open_test_vault("binding");
        vault
            .create(
                "b-1".into(),
                "Acme portal",
                SecretKind::Credential,
                Some("acme.example"),
                b"pw".to_vec(),
            )
            .expect("create");
        // Exact host + subdomain allowed.
        assert!(vault.get_for_domain("b-1", "acme.example").is_ok());
        assert!(vault.get_for_domain("b-1", "portal.acme.example").is_ok());
        // Sibling and lookalike refused (dot-anchored).
        let err = vault
            .get_for_domain("b-1", "notacme.example")
            .expect_err("sibling");
        assert!(err.to_string().contains("domain-bound refusal"), "{err}");
        let err = vault
            .get_for_domain("b-1", "evilacme.example")
            .expect_err("lookalike");
        assert!(err.to_string().contains("domain-bound refusal"), "{err}");
        // Unbound secret refused for fill.
        vault
            .create(
                "b-2".into(),
                "no binding",
                SecretKind::Opaque,
                None,
                b"x".to_vec(),
            )
            .expect("create unbound");
        assert!(vault.get_for_domain("b-2", "acme.example").is_err());
        vault.destroy().expect("destroy scope");
    }

    #[test]
    fn empty_passphrase_is_refused_even_when_keyring_absent() {
        let dir = tempfile::tempdir().expect("tmpdir");
        let path = dir.path().join("v.bin");
        let res = Vault::open(path, Some("   "));
        // Either the keyring probe succeeded (backend works, passphrase
        // not needed) or we must see the honest PassphraseRequired error.
        match res {
            Ok(v) => assert_eq!(v.describe(), "os-keyring"),
            Err(e) => assert!(matches!(e, VaultError::PassphraseRequired), "{e}"),
        }
    }

    #[test]
    fn totp_end_to_end_through_the_vault() {
        let mut vault = open_test_vault("totp");
        vault
            .create(
                "t-1".into(),
                "Acme 2FA",
                SecretKind::Totp,
                Some("acme.example"),
                b"JBSWY3DPEHPK3PXP".to_vec(),
            )
            .expect("create");
        // Seed decodes to b"Hello!\xDE\xAD\xBE\xEF"; verify the vault path
        // computes identically to the raw totp module at a fixed time.
        let raw = crate::totp::base32_decode("JBSWY3DPEHPK3PXP").expect("seed");
        let want = crate::totp::totp_at(&raw, 59, 30, 6, TotpAlgo::Sha1).expect("raw code");
        let got = vault
            .totp_code("t-1", 59, 30, 6, TotpAlgo::Sha1)
            .expect("vault code");
        assert_eq!(got, want);
        vault.destroy().expect("destroy scope");
    }
}
