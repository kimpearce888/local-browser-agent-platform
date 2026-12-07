use thiserror::Error;

/// Everything the secrets plane can honestly fail with.
#[derive(Debug, Error)]
pub enum VaultError {
    #[error("vault: keyring backend unavailable: {0}")]
    KeyringUnavailable(String),

    #[error("vault: encrypted-file fallback requires a non-empty LBAP_VAULT_PASSPHRASE (a vault silently keyed with a known value is theater)")]
    PassphraseRequired,

    #[error("vault: io failure on {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },

    #[error("vault: file at {path} is not an LBAP vault (bad magic)")]
    BadMagic { path: String },

    #[error("vault: unsupported vault file version {version} in {path}")]
    BadVersion { path: String, version: u8 },

    #[error("vault: sealed blob failed AEAD verification (wrong passphrase or tampered file)")]
    AuthFailed,

    #[error("vault: record blob failed to parse: {0}")]
    BlobCorrupt(String),

    #[error("vault: secret '{0}' not found")]
    NotFound(String),

    #[error("vault: invalid domain binding '{0}' (host only, no scheme/port/path)")]
    BadDomainBinding(String),

    #[error("vault: invalid TOTP setup: {0}")]
    BadTotp(String),

    #[error("vault: canary redactor needs at least one non-empty canary value")]
    EmptyCanary,

    #[error("vault: {0}")]
    Other(String),
}

pub type VaultResult<T> = Result<T, VaultError>;
