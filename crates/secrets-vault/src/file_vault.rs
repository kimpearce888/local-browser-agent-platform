//! Encrypted-file vault: Argon2id (OWASP baseline: 19 MiB, t=2, p=1)
//! derives the 32-byte key from the passphrase; the whole record map is
//! sealed with XChaCha20-Poly1305 under a fresh 24-byte nonce. On-disk
//! layout: `MAGIC(8) | version(1) | salt(16) | nonce(24) | AEAD(blob)`.
//! Writes are temp+rename atomic (the ArtifactStore convention).

use argon2::Argon2;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::XChaCha20Poly1305;
use chacha20poly1305::{Key, XNonce};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::error::{VaultError, VaultResult};
use crate::record::BlobRecord;

const MAGIC: &[u8; 8] = b"LBAPVLT1";
const VERSION: u8 = 1;
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 24;
/// OWASP Argon2id baseline (RFC 9106-recommended second option):
/// 19 MiB memory, 2 iterations, parallelism 1.
const ARGON_M_KIB: u32 = 19_456;
const ARGON_T: u32 = 2;
const ARGON_P: u32 = 1;

/// The decrypted vault contents.
#[derive(Debug, Serialize, Deserialize, Default)]
pub(crate) struct VaultBlob {
    pub records: BTreeMap<String, BlobRecord>,
}

/// base64 (standard alphabet, padded) helpers for the value field.
pub(crate) fn b64_encode(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).map(|b| *b as u32);
        let b2 = chunk.get(2).map(|b| *b as u32);
        let push = |out: &mut String, idx: u32| out.push(T[(idx & 0x3f) as usize] as char);
        push(&mut out, b0 >> 2);
        push(&mut out, (b0 << 4) | b1.unwrap_or(0) >> 4);
        if let Some(v1) = b1 {
            push(&mut out, v1 << 2 | b2.unwrap_or(0) >> 6);
        } else {
            out.push('=');
        }
        if let Some(v2) = b2 {
            push(&mut out, v2);
        } else {
            out.push('=');
        }
    }
    out
}

pub(crate) fn b64_decode(raw: &str) -> Result<Vec<u8>, String> {
    let mut vals = Vec::with_capacity(raw.len());
    for c in raw.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' => continue,
            _ => return Err(format!("invalid base64 byte {c:#x}")),
        };
        vals.push(v);
    }
    let mut out = Vec::with_capacity(vals.len() * 3 / 4);
    for chunk in vals.chunks(4) {
        match chunk.len() {
            4 => {
                out.push(chunk[0] << 2 | chunk[1] >> 4);
                out.push(chunk[1] << 4 | chunk[2] >> 2);
                out.push(chunk[2] << 6 | chunk[3]);
            }
            3 => {
                out.push(chunk[0] << 2 | chunk[1] >> 4);
                out.push(chunk[1] << 4 | chunk[2] >> 2);
            }
            2 => out.push(chunk[0] << 2 | chunk[1] >> 4),
            _ => return Err("truncated base64".into()),
        }
    }
    Ok(out)
}

fn fill(buf: &mut [u8]) -> VaultResult<()> {
    getrandom::fill(buf).map_err(|e| VaultError::Other(format!("csprng: {e}")))
}

fn derive_key(passphrase: &str, salt: &[u8]) -> VaultResult<[u8; 32]> {
    let mut key = [0u8; 32];
    Argon2::new(
        argon2::Algorithm::Argon2id,
        argon2::Version::V0x13,
        argon2::Params::new(ARGON_M_KIB, ARGON_T, ARGON_P, Some(32))
            .map_err(|e| VaultError::Other(format!("argon2 params: {e}")))?,
    )
    .hash_password_into(passphrase.as_bytes(), salt, &mut key)
    .map_err(|e| VaultError::Other(format!("argon2 kdf: {e}")))?;
    Ok(key)
}

/// One on-disk encrypted vault file.
#[derive(Debug)]
pub struct FileVault {
    path: PathBuf,
}

impl FileVault {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Parse + AEAD-verify + decrypt into the record map.
    pub(crate) fn load(&self, passphrase: &str) -> VaultResult<VaultBlob> {
        let raw = std::fs::read(&self.path).map_err(|source| VaultError::Io {
            path: self.path.display().to_string(),
            source,
        })?;
        if raw.len() < 8 + 1 + SALT_LEN + NONCE_LEN || &raw[..8] != MAGIC {
            return Err(VaultError::BadMagic {
                path: self.path.display().to_string(),
            });
        }
        if raw[8] != VERSION {
            return Err(VaultError::BadVersion {
                path: self.path.display().to_string(),
                version: raw[8],
            });
        }
        let salt = &raw[9..9 + SALT_LEN];
        let nonce = &raw[9 + SALT_LEN..9 + SALT_LEN + NONCE_LEN];
        let ct = &raw[9 + SALT_LEN + NONCE_LEN..];
        let key = derive_key(passphrase, salt)?;
        let key_arr: Key = key.into();
        let nonce_arr: XNonce = XNonce::try_from(nonce).map_err(|_| VaultError::BadMagic {
            path: self.path.display().to_string(),
        })?;
        let cipher = XChaCha20Poly1305::new(&key_arr);
        let plain = cipher
            .decrypt(
                &nonce_arr,
                Payload {
                    msg: ct,
                    aad: MAGIC,
                },
            )
            .map_err(|_| VaultError::AuthFailed)?;
        serde_json::from_slice(&plain).map_err(|e| VaultError::BlobCorrupt(e.to_string()))
    }

    /// Seal the blob under a FRESH salt + nonce (fresh salt each write
    /// keeps Argon2id from reuse; fresh nonce is mandatory for AEAD).
    pub(crate) fn save(&self, passphrase: &str, blob: &VaultBlob) -> VaultResult<()> {
        if passphrase.is_empty() {
            return Err(VaultError::PassphraseRequired);
        }
        let mut salt = [0u8; SALT_LEN];
        let mut nonce = [0u8; NONCE_LEN];
        fill(&mut salt)?;
        fill(&mut nonce)?;
        let key = derive_key(passphrase, &salt)?;
        let key_arr: Key = key.into();
        let nonce_arr: XNonce = nonce.into();
        let cipher = XChaCha20Poly1305::new(&key_arr);
        let plain = serde_json::to_vec(blob)
            .map_err(|e| VaultError::Other(format!("blob serialize: {e}")))?;
        let ct = cipher
            .encrypt(
                &nonce_arr,
                Payload {
                    msg: &plain,
                    aad: MAGIC,
                },
            )
            .map_err(|e| VaultError::Other(format!("aead seal: {e}")))?;
        let mut out = Vec::with_capacity(9 + SALT_LEN + NONCE_LEN + ct.len());
        out.extend_from_slice(MAGIC);
        out.push(VERSION);
        out.extend_from_slice(&salt);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        // temp + rename atomicity: same directory, no partial vault ever.
        let parent = self
            .path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        std::fs::create_dir_all(&parent).map_err(|source| VaultError::Io {
            path: parent.display().to_string(),
            source,
        })?;
        let tmp = parent.join(format!(
            ".{}.tmp-{}",
            self.path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "vault".into()),
            std::process::id()
        ));
        {
            let mut f = std::fs::File::create(&tmp).map_err(|source| VaultError::Io {
                path: tmp.display().to_string(),
                source,
            })?;
            f.write_all(&out).map_err(|source| VaultError::Io {
                path: tmp.display().to_string(),
                source,
            })?;
            f.sync_all().map_err(|source| VaultError::Io {
                path: tmp.display().to_string(),
                source,
            })?;
        }
        std::fs::rename(&tmp, &self.path).map_err(|source| VaultError::Io {
            path: self.path.display().to_string(),
            source,
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::{SecretKind, SecretRecord};

    fn rec(id: &str, value: &str) -> SecretRecord {
        SecretRecord::new(
            id.into(),
            "test".into(),
            SecretKind::Credential,
            Some("example.com"),
            value.as_bytes().to_vec(),
        )
        .expect("record")
    }

    #[test]
    fn roundtrip_and_fresh_salt_each_save() {
        let dir = tempfile::tempdir().expect("tmpdir");
        let path = dir.path().join("vault.bin");
        let vault = FileVault::new(&path);
        vault
            .save("correct horse battery staple", &VaultBlob::default())
            .expect("save 1");
        let first = std::fs::read(&path).expect("bytes 1");
        let mut blob = vault.load("correct horse battery staple").expect("load");
        blob.records
            .insert("k1".into(), rec("k1", "value-one").to_blob());
        vault
            .save("correct horse battery staple", &blob)
            .expect("save 2");
        let second = std::fs::read(&path).expect("bytes 2");
        // Fresh salt + nonce per save => ciphertexts differ entirely.
        assert_ne!(&first[9..25], &second[9..25], "salt must be fresh");
        assert_ne!(&first[33..], &second[33..], "ciphertext must differ");
        let blob = vault.load("correct horse battery staple").expect("reload");
        let back = SecretRecord::from_blob("k1".into(), blob.records["k1"].clone()).expect("rec");
        assert_eq!(back.value_as_string(), "value-one");
    }

    #[test]
    fn wrong_passphrase_is_an_aead_failure_not_a_panic() {
        let dir = tempfile::tempdir().expect("tmpdir");
        let vault = FileVault::new(dir.path().join("v.bin"));
        vault.save("right", &VaultBlob::default()).expect("save");
        assert!(matches!(
            vault.load("wrong"),
            Err(VaultError::AuthFailed) | Err(VaultError::Other(_))
        ));
    }

    #[test]
    fn tampered_ciphertext_refused() {
        let dir = tempfile::tempdir().expect("tmpdir");
        let path = dir.path().join("v.bin");
        let vault = FileVault::new(&path);
        vault.save("pw", &VaultBlob::default()).expect("save");
        let mut bytes = std::fs::read(&path).expect("bytes");
        let last = bytes.len() - 1;
        bytes[last] ^= 0x01;
        std::fs::write(&path, bytes).expect("rewrite");
        assert!(matches!(vault.load("pw"), Err(VaultError::AuthFailed)));
    }

    #[test]
    fn magic_and_version_enforced() {
        let dir = tempfile::tempdir().expect("tmpdir");
        let path = dir.path().join("v.bin");
        let vault = FileVault::new(&path);
        vault.save("pw", &VaultBlob::default()).expect("save");
        let mut bytes = std::fs::read(&path).expect("bytes");
        bytes[0] = b'X';
        std::fs::write(&path, bytes).expect("rewrite");
        assert!(matches!(vault.load("pw"), Err(VaultError::BadMagic { .. })));
    }

    #[test]
    fn empty_passphrase_refused_before_any_bytes_are_written() {
        let dir = tempfile::tempdir().expect("tmpdir");
        let path = dir.path().join("v.bin");
        let vault = FileVault::new(&path);
        assert!(matches!(
            vault.save("", &VaultBlob::default()),
            Err(VaultError::PassphraseRequired)
        ));
        assert!(!path.exists(), "no file may appear for an empty passphrase");
    }

    #[test]
    fn b64_helpers_roundtrip() {
        for case in [
            b"".as_slice(),
            b"a",
            b"ab",
            b"abc",
            b"\xDE\xAD\xBE\xEF\x00\xff",
        ] {
            assert_eq!(
                b64_decode(&b64_encode(case)).expect("decode"),
                case,
                "{case:?}"
            );
        }
    }
}
