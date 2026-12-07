use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

/// What kind of secret a record carries. `Credential` pairs a login name
/// with a password value (M3-03b's fill broker is domain-bound to it);
/// `Totp` carries the base32 seed; `Opaque` is free-form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretKind {
    Credential,
    Totp,
    Opaque,
}

impl SecretKind {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "credential" => Some(Self::Credential),
            "totp" => Some(Self::Totp),
            "opaque" => Some(Self::Opaque),
            _ => None,
        }
    }
}

/// A stored secret. The VALUE lives only in memory ([`SecretRecord::value`],
/// zeroized on drop) and inside the sealed blob — it is deliberately NOT a
/// field of the serialized metadata.
#[derive(Clone)]
pub struct SecretRecord {
    pub id: String,
    pub name: String,
    pub kind: SecretKind,
    /// Registrable domain this secret may be used on (e.g. `example.com`).
    /// `None` for secrets with no browser-fill binding.
    pub domain_binding: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    /// The value owns its own wipe: `Zeroizing` wipes it on drop (incl.
    /// through `Clone`-produced copies), so no manual `Drop` is needed.
    value: Zeroizing<Vec<u8>>,
}

impl std::fmt::Debug for SecretRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretRecord")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("domain_binding", &self.domain_binding)
            .field("value", &"[REDACTED]")
            .finish()
    }
}

/// Normalized, validated domain binding: lowercase host, no scheme, port,
/// path or trailing dot. Registrable-domain semantics (the record may be
/// used on the host or any subdomain) are enforced by the fill broker.
pub fn validate_domain_binding(raw: &str) -> Result<String, crate::VaultError> {
    let host = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty()
        || host.contains("://")
        || host.contains('/')
        || host.contains(':')
        || host.contains('@')
        || host.contains(' ')
        || host.starts_with('.')
    {
        return Err(crate::VaultError::BadDomainBinding(raw.to_string()));
    }
    Ok(host)
}

impl SecretRecord {
    pub fn new(
        id: String,
        name: String,
        kind: SecretKind,
        domain_binding: Option<&str>,
        value: impl Into<Zeroizing<Vec<u8>>>,
    ) -> Result<Self, crate::VaultError> {
        let binding = match domain_binding {
            Some(raw) => Some(validate_domain_binding(raw)?),
            None => None,
        };
        let now = chrono::Utc::now().to_rfc3339();
        Ok(Self {
            id,
            name: name.trim().to_string(),
            kind,
            domain_binding: binding,
            created_at: now.clone(),
            updated_at: now,
            value: value.into(),
        })
    }

    /// The secret bytes (callers must treat as sensitive).
    pub fn value(&self) -> &[u8] {
        &self.value
    }

    /// Consumes the record, returning the value still wrapped in its
    /// `Zeroizing` guard (the remaining shell drops clean).
    pub fn into_value(mut self) -> Zeroizing<Vec<u8>> {
        std::mem::take(&mut self.value)
    }

    /// Value as UTF-8 lossy (for password-style secrets).
    pub fn value_as_string(&self) -> String {
        String::from_utf8_lossy(&self.value).into_owned()
    }

    /// The persisted form: value INCLUDED (this only ever crosses the
    /// AEAD boundary or the OS keyring — never logs or metadata APIs).
    pub(crate) fn to_blob(&self) -> BlobRecord {
        BlobRecord {
            name: self.name.clone(),
            kind: self.kind,
            domain_binding: self.domain_binding.clone(),
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
            value_b64: crate::file_vault::b64_encode(&self.value),
        }
    }

    pub(crate) fn from_blob(id: String, blob: BlobRecord) -> Result<Self, crate::VaultError> {
        let value = crate::file_vault::b64_decode(&blob.value_b64)
            .map_err(|e| crate::VaultError::BlobCorrupt(format!("value_b64: {e}")))?;
        Ok(Self {
            id,
            name: blob.name,
            kind: blob.kind,
            domain_binding: blob.domain_binding,
            created_at: blob.created_at,
            updated_at: blob.updated_at,
            value: Zeroizing::new(value),
        })
    }

    /// Value-free view for list/audit surfaces.
    pub fn metadata(&self) -> SecretMetadata {
        SecretMetadata {
            id: self.id.clone(),
            name: self.name.clone(),
            kind: self.kind,
            domain_binding: self.domain_binding.clone(),
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
        }
    }
}

/// Metadata carries NO secret material by construction.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SecretMetadata {
    pub id: String,
    pub name: String,
    pub kind: SecretKind,
    pub domain_binding: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Serialized form of one record (value as base64) — lives ONLY inside
/// the sealed blob / keyring entry payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct BlobRecord {
    pub name: String,
    pub kind: SecretKind,
    pub domain_binding: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub value_b64: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_renders_the_value() {
        let rec = SecretRecord::new(
            "s1".into(),
            "GitHub login".into(),
            SecretKind::Credential,
            Some("GitHub.COM."),
            b"hunter2-canary-0123456789".to_vec(),
        )
        .expect("record");
        let dbg = format!("{rec:?}");
        assert!(!dbg.contains("hunter2"), "{dbg}");
        assert!(dbg.contains("[REDACTED]"), "{dbg}");
        // Binding normalized: lowercase, trailing dot stripped.
        assert_eq!(rec.domain_binding.as_deref(), Some("github.com"));
    }

    #[test]
    fn metadata_carries_no_value() {
        let rec = SecretRecord::new(
            "s2".into(),
            "n".into(),
            SecretKind::Opaque,
            None,
            b"topsecret".to_vec(),
        )
        .expect("record");
        let meta = rec.metadata();
        let json = serde_json::to_string(&meta).expect("meta json");
        assert!(!json.contains("topsecret"), "{json}");
    }

    #[test]
    fn domain_binding_validation() {
        assert!(validate_domain_binding("Example.COM.").is_ok());
        for bad in [
            "https://example.com",
            "example.com:8080",
            "example.com/path",
            "user@example.com",
            ".example.com",
            "",
        ] {
            assert!(
                matches!(
                    validate_domain_binding(bad),
                    Err(crate::VaultError::BadDomainBinding(_))
                ),
                "{bad} must be refused"
            );
        }
    }

    #[test]
    fn blob_roundtrip_preserves_value() {
        let rec = SecretRecord::new(
            "s3".into(),
            "n".into(),
            SecretKind::Totp,
            Some("example.com"),
            b"JBSWY3DPEHPK3PXP".to_vec(),
        )
        .expect("record");
        let blob = rec.to_blob();
        let back = SecretRecord::from_blob("s3".into(), blob).expect("from blob");
        assert_eq!(back.value(), rec.value());
    }
}
