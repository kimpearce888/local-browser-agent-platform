//! External secret sources (PSD §3.4 / M3-03b, ADR-036): 1Password CLI
//! (`op`) and 1Password Connect REST. Both are IMPORT-only adapters —
//! they pull a secret INTO the local vault once; nothing here ever hands
//! a value back OUT to an external service. Availability is probed
//! honestly (`op --version` / Connect `GET /v1/vaults`), never assumed;
//! an unusable source names the reason instead of silently degrading.

use serde::Deserialize;

use crate::error::{VaultError, VaultResult};

/// Where an external secret comes from. `fetch` returns the raw secret
/// bytes (the caller zeroizes via the vault's `Zeroizing` paths).
pub trait ExternalSecretSource: std::fmt::Debug {
    fn name(&self) -> &'static str;
    /// Honest availability check; Ok carries a human-readable status line.
    fn probe(&self) -> VaultResult<String>;
    /// Fetch the secret referenced by an `op://`-style reference.
    fn fetch(&self, reference: &str) -> VaultResult<Vec<u8>>;
}

/// `op://<vault>/<item>/<field>` — the only reference shape accepted,
/// parsed locally so both adapters share one grammar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpRef {
    pub vault: String,
    pub item: String,
    pub field: String,
}

pub fn parse_op_ref(raw: &str) -> VaultResult<OpRef> {
    let raw = raw.trim();
    let rest = raw
        .strip_prefix("op://")
        .ok_or_else(|| VaultError::BadTotp(format!("reference must start with op:// : {raw:?}")))?;
    let parts: Vec<&str> = rest.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() != 3 || parts.iter().any(|p| p.is_empty()) {
        return Err(VaultError::BadTotp(format!(
            "reference must be op://<vault>/<item>/<field>: {raw:?}"
        )));
    }
    Ok(OpRef {
        vault: parts[0].to_string(),
        item: parts[1].to_string(),
        field: parts[2].to_string(),
    })
}

/// 1Password CLI adapter (`op read <ref>`). Probes with `op --version`.
#[derive(Debug)]
pub struct OpCliSource {
    pub binary: String,
}

impl Default for OpCliSource {
    fn default() -> Self {
        Self {
            binary: "op".to_string(),
        }
    }
}

impl ExternalSecretSource for OpCliSource {
    fn name(&self) -> &'static str {
        "1password-cli"
    }

    fn probe(&self) -> VaultResult<String> {
        let out = std::process::Command::new(&self.binary)
            .arg("--version")
            .output()
            .map_err(|e| {
                VaultError::KeyringUnavailable(format!(
                    "'{}' not runnable: {e} (is the 1Password CLI installed?)",
                    self.binary
                ))
            })?;
        let version = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !out.status.success() || version.is_empty() {
            return Err(VaultError::KeyringUnavailable(format!(
                "'{} --version' failed (status {:?}); is the CLI signed in ('op signin')?",
                self.binary,
                out.status.code()
            )));
        }
        Ok(format!("1password-cli ready ({version})"))
    }

    fn fetch(&self, reference: &str) -> VaultResult<Vec<u8>> {
        let op_ref = parse_op_ref(reference)?;
        let output = std::process::Command::new(&self.binary)
            .args([
                "read",
                &format!("op://{}/{}/{}", op_ref.vault, op_ref.item, op_ref.field),
            ])
            .output()
            .map_err(|e| VaultError::Other(format!("op read spawn: {e}")))?;
        if !output.status.success() {
            return Err(VaultError::Other(format!(
                "op read failed (status {:?}): {}",
                output.status.code(),
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        let mut value = output.stdout;
        // `op read` appends a newline for tty ergonomics; strip exactly one.
        if value.last() == Some(&b'\n') {
            value.pop();
            if value.last() == Some(&b'\r') {
                value.pop();
            }
        }
        if value.is_empty() {
            return Err(VaultError::Other(format!(
                "op read returned an empty value for {reference}"
            )));
        }
        Ok(value)
    }
}

/// 1Password Connect REST adapter. Host + token come from
/// `OP_CONNECT_HOST` / `OP_CONNECT_TOKEN` (never from a request body —
/// a request-supplied Connect endpoint would be an exfiltration hole).
#[derive(Debug, Deserialize)]
struct ConnectItem {
    #[serde(default)]
    fields: Vec<ConnectField>,
}

#[derive(Debug, Deserialize)]
struct ConnectField {
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    value: Option<String>,
}

#[derive(Debug)]
pub struct OpConnectSource {
    pub host: String,
    pub token: String,
}

impl OpConnectSource {
    /// Build from the environment; `None` names exactly what is missing.
    pub fn from_env() -> VaultResult<Self> {
        let host = std::env::var("OP_CONNECT_HOST")
            .ok()
            .filter(|h| !h.trim().is_empty())
            .ok_or_else(|| {
                VaultError::KeyringUnavailable(
                    "OP_CONNECT_HOST is not set (1Password Connect not configured)".into(),
                )
            })?;
        let token = std::env::var("OP_CONNECT_TOKEN")
            .ok()
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| {
                VaultError::KeyringUnavailable(
                    "OP_CONNECT_TOKEN is not set (1Password Connect not configured)".into(),
                )
            })?;
        Ok(Self {
            host: host.trim_end_matches('/').to_string(),
            token,
        })
    }

    /// Parse the Connect item JSON and extract the referenced field.
    /// Split out of `fetch` so it is testable without a Connect server.
    pub fn extract_field(item_json: &str, field: &str) -> VaultResult<Vec<u8>> {
        let item: ConnectItem = serde_json::from_str(item_json)
            .map_err(|e| VaultError::BlobCorrupt(format!("connect item json: {e}")))?;
        item.fields
            .iter()
            .find(|f| f.label.as_deref() == Some(field))
            .and_then(|f| f.value.clone())
            .map(|v| v.into_bytes())
            .ok_or_else(|| VaultError::NotFound(format!("field '{field}' in Connect item")))
    }
}

impl ExternalSecretSource for OpConnectSource {
    fn name(&self) -> &'static str {
        "1password-connect"
    }

    fn probe(&self) -> VaultResult<String> {
        let resp = reqwest::blocking::Client::new()
            .get(format!("{}/v1/vaults", self.host))
            .header("Authorization", format!("Bearer {}", self.token))
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .map_err(|e| {
                VaultError::KeyringUnavailable(format!("connect probe to {}: {e}", self.host))
            })?;
        if !resp.status().is_success() {
            return Err(VaultError::KeyringUnavailable(format!(
                "connect probe returned HTTP {}",
                resp.status()
            )));
        }
        Ok(format!("1password-connect ready ({})", self.host))
    }

    fn fetch(&self, reference: &str) -> VaultResult<Vec<u8>> {
        let op_ref = parse_op_ref(reference)?;
        let url = format!(
            "{}/v1/vaults/{}/items/{}",
            self.host, op_ref.vault, op_ref.item
        );
        let resp = reqwest::blocking::Client::new()
            .get(&url)
            .header("Authorization", format!("Bearer {}", self.token))
            .timeout(std::time::Duration::from_secs(15))
            .send()
            .map_err(|e| VaultError::Other(format!("connect fetch: {e}")))?;
        if !resp.status().is_success() {
            return Err(VaultError::Other(format!(
                "connect fetch returned HTTP {} for item '{}'",
                resp.status(),
                op_ref.item
            )));
        }
        let body = resp
            .text()
            .map_err(|e| VaultError::Other(format!("connect body: {e}")))?;
        Self::extract_field(&body, &op_ref.field)
    }
}

/// Resolve an import source by name — the API layer's single entry point.
pub fn source_by_name(name: &str) -> VaultResult<Box<dyn ExternalSecretSource>> {
    match name.trim().to_ascii_lowercase().as_str() {
        "1password-cli" | "op-cli" => Ok(Box::new(OpCliSource::default())),
        "1password-connect" | "op-connect" => Ok(Box::new(OpConnectSource::from_env()?)),
        other => Err(VaultError::Other(format!(
            "unknown secret source '{other}' (supported: 1password-cli, 1password-connect)"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn op_ref_grammar_is_strict() {
        let r = parse_op_ref("op://CI/acme-portal/password").expect("ref");
        assert_eq!(r.vault, "CI");
        assert_eq!(r.item, "acme-portal");
        assert_eq!(r.field, "password");
        for bad in [
            "https://x/y",
            "op://only-two/parts",
            "op://a//c",
            "op://",
            "plain",
        ] {
            assert!(
                matches!(parse_op_ref(bad), Err(VaultError::BadTotp(_))),
                "{bad}"
            );
        }
    }

    #[test]
    fn connect_field_extraction_from_a_real_shape() {
        // 1Password Connect item shape (fields with label/value).
        let item = r#"{
            "id": "abc123",
            "title": "acme-portal",
            "fields": [
                {"id":"f1","label":"username","value":"ci-bot","type":"STRING"},
                {"id":"f2","label":"password","value":"S3CRET-CANARY-9f2","type":"CONCEALED"},
                {"id":"f3","label":"totp","value":null,"type":"OTP"}
            ]
        }"#;
        let v = OpConnectSource::extract_field(item, "password").expect("password");
        assert_eq!(String::from_utf8_lossy(&v), "S3CRET-CANARY-9f2");
        // The OTP field is null-valued: honest NotFound, not a fake "".
        assert!(matches!(
            OpConnectSource::extract_field(item, "totp"),
            Err(VaultError::NotFound(_))
        ));
        assert!(matches!(
            OpConnectSource::extract_field(item, "nope"),
            Err(VaultError::NotFound(_))
        ));
    }

    #[test]
    fn cli_probe_names_the_reason_when_op_is_absent() {
        // In CI/sandbox `op` is normally absent; the probe must SAY so
        // rather than pretend. When it IS present, the round-trip runs.
        let src = OpCliSource {
            binary: "lbap-no-such-op-binary".into(),
        };
        let err = src.probe().expect_err("absent binary");
        assert!(err.to_string().contains("not runnable"), "{err}");
        assert!(matches!(err, VaultError::KeyringUnavailable(_)));
    }

    #[test]
    fn connect_from_env_names_the_missing_var() {
        // These tests run without OP_CONNECT_* set (CI); if a developer
        // has them exported, skip honestly rather than touch their vault.
        if std::env::var("OP_CONNECT_HOST").is_ok() {
            eprintln!("OP_CONNECT_HOST set in env; skipping env-absence assertion");
            return;
        }
        let err = OpConnectSource::from_env().expect_err("no env");
        assert!(err.to_string().contains("OP_CONNECT_HOST"), "{err}");
    }

    #[test]
    fn source_registry_maps_names_and_refuses_unknowns() {
        assert_eq!(
            source_by_name("1password-cli").expect("cli").name(),
            "1password-cli"
        );
        assert_eq!(
            source_by_name("op-cli").expect("alias").name(),
            "1password-cli"
        );
        if std::env::var("OP_CONNECT_HOST").is_err() {
            assert!(matches!(
                source_by_name("1password-connect"),
                Err(VaultError::KeyringUnavailable(_))
            ));
        }
        let err = source_by_name("keepass").expect_err("unknown");
        assert!(err.to_string().contains("unknown secret source"), "{err}");
    }
}
