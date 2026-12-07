//! LBAP secrets plane (PSD §3.4 / M3-03a, ADR-035).
//!
//! Three independently-testable pillars, all in one crate because they
//! share the same threat model (untrusted Python must never observe a
//! secret) and the same redaction discipline:
//!
//! 1. **Vault** ([`vault::Vault`]): OS keyring first (kernel keyutils —
//!    no dbus required, probed with a REAL set/get/delete round-trip),
//!    falling back to an encrypted file sealed with Argon2id (OWASP
//!    baseline: 19 MiB, t=2, p=1) + XChaCha20-Poly1305. The fallback
//!    refuses to run without a non-empty passphrase (`LBAP_VAULT_PASSPHRASE`)
//!    — a vault that silently encrypts with a known key is theater.
//! 2. **TOTP** ([`totp`]): RFC 6238 (SHA-1/SHA-256, 6/8 digits), verified
//!    against the RFC's own test vectors.
//! 3. **Canary redaction** ([`canary`]): planted canary values are
//!    scrubbed from persisted text; `storage` installs a process-global
//!    redactor and applies it on the run-event write path so a leaked
//!    secret never reaches the durable DB.
//!
//! Honesty notes: secret VALUES are never rendered by `Debug`/`Display`
//! or serialized by the metadata API; keyring entries carry the record
//! JSON *with* the value (the OS keyring IS the encryption boundary);
//! the fill broker that hands secrets to the browser plane but never
//! back to Python lands with M3-03b.

pub mod canary;
pub mod error;
pub mod external;
pub mod file_vault;
pub mod keyring_store;
pub mod record;
pub mod totp;
pub mod vault;

pub use canary::CanaryRedactor;
pub use error::VaultError;
pub use external::{source_by_name, ExternalSecretSource, OpCliSource, OpConnectSource};
pub use record::{SecretKind, SecretMetadata, SecretRecord};
pub use vault::Vault;
