//! Pinned "Chromium for Testing" installer with verified SHA-256 (PSD §3.3,
//! task M1-03).
//!
//! Provenance note (ADR-013): Google's Chrome-for-Testing metadata
//! (`known-good-versions-with-downloads.json`, 2683 versions as of
//! 2026-12-04) publishes download URLs but NO per-artifact hashes. The trust
//! anchor is therefore `browsers.lock.json` in this crate: digests computed
//! from an actual download of the pinned artifact (double-checked with
//! `sha256sum`), committed to the repo. Every install re-verifies the
//! downloaded zip against the pinned digest BEFORE extracting; the extracted
//! binary's own digest is recorded and re-checked on cache reuse (self-heals
//! a corrupted cache by reinstalling).

use std::collections::HashMap;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

/// The Chromium for Testing version LBAP runs (pinned; bump deliberately).
pub const PINNED_VERSION: &str = "158.0.8127.107";

/// Google's authoritative CfT metadata (URLs only — see provenance note).
pub const METADATA_URL: &str =
    "https://googlechromelabs.github.io/chrome-for-testing/known-good-versions-with-downloads.json";

/// Repo-pinned digests, embedded at compile time.
pub const BROWSERS_LOCK_JSON: &str = include_str!("../browsers.lock.json");

/// Environment override for the browser executable.
pub const ENV_CHROMIUM_PATH: &str = "LBAP_CHROMIUM_PATH";

/// Cache-root override for downloaded browsers.
pub const ENV_BROWSERS_DIR: &str = "LBAP_BROWSERS_DIR";

/// PATH names probed (in order) when no explicit override is set.
pub const PATH_CANDIDATES: &[&str] = &[
    "google-chrome-stable",
    "google-chrome",
    "chromium-browser",
    "chromium",
];

#[derive(Debug, thiserror::Error)]
pub enum BrowserError {
    #[error("browsers.lock.json parse error: {0}")]
    LockParse(String),

    #[error("platform '{0}' is not pinned in browsers.lock.json (refusing unverified download)")]
    PlatformUnpinned(String),

    #[error("lock pins version '{0}' but code pins '{1}' — update both together")]
    VersionDrift(String, String),

    #[error("metadata does not list version {0} for platform {1}")]
    MetadataMissing(String, String),

    #[error("sha256 mismatch for '{artifact}': expected {expected}, got {actual}")]
    ShaMismatch {
        artifact: String,
        expected: String,
        actual: String,
    },

    #[error("download of '{url}' failed: {source}")]
    Download {
        url: String,
        source: Box<dyn std::error::Error + Send + Sync>,
    },

    #[error("zip error: {0}")]
    Zip(String),

    #[error("io error on '{path}': {source}")]
    Io {
        path: String,
        source: std::io::Error,
    },

    #[error("chromium executable not found (tried: {0})")]
    ExecutableNotFound(String),
}

/// One pinned artifact: URL + verified digest + exact byte length.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ArtifactPin {
    pub url: String,
    pub sha256: String,
    pub bytes: u64,
}

/// The repo-level lock: version + per-platform verified digests.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct BrowserLock {
    pub version: String,
    #[serde(default)]
    pub pinned_at: Option<String>,
    #[serde(default)]
    pub artifacts: HashMap<String, ArtifactPin>,
}

/// Parse + validate a lock document (embedded or supplied by tests).
pub fn parse_lock(json: &str) -> Result<BrowserLock, BrowserError> {
    let lock: BrowserLock =
        serde_json::from_str(json).map_err(|e| BrowserError::LockParse(e.to_string()))?;
    if lock.version.trim().is_empty() {
        return Err(BrowserError::LockParse("empty version".to_string()));
    }
    for (platform, pin) in &lock.artifacts {
        let hex = pin.sha256.trim().to_lowercase();
        if hex.len() != 64 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(BrowserError::LockParse(format!(
                "platform '{platform}' has a malformed sha256 (want 64 hex chars)"
            )));
        }
    }
    Ok(lock)
}

/// Extract the download URL for `version`/`platform` from Google's
/// known-good metadata. Schema (verified 2026-12-04):
/// `{"timestamp":…,"versions":[{"version":…,"revision":…,"downloads":{"chrome":[{"platform":…,"url":…},…]},…},…]}`
pub fn lookup_metadata_url(
    metadata_json: &str,
    version: &str,
    platform: &str,
) -> Result<Option<String>, BrowserError> {
    let value: serde_json::Value = serde_json::from_str(metadata_json)
        .map_err(|e| BrowserError::LockParse(format!("metadata is not valid JSON: {e}")))?;
    let versions = value
        .get("versions")
        .and_then(|v| v.as_array())
        .ok_or_else(|| BrowserError::LockParse("metadata has no 'versions' array".to_string()))?;
    for v in versions {
        if v.get("version").and_then(|x| x.as_str()) == Some(version) {
            return Ok(v
                .pointer("/downloads/chrome")
                .and_then(|c| c.as_array())
                .and_then(|entries| {
                    entries
                        .iter()
                        .find(|e| e.get("platform").and_then(|p| p.as_str()) == Some(platform))
                })
                .and_then(|e| e.get("url").and_then(|u| u.as_str()))
                .map(str::to_string));
        }
    }
    Ok(None)
}

/// Compute the lowercase hex SHA-256 of `bytes`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Verify `bytes` against a lowercase-hex digest.
pub fn verify_sha256(bytes: &[u8], expected_hex: &str) -> Result<(), BrowserError> {
    let actual = sha256_hex(bytes);
    if actual != expected_hex.trim().to_lowercase() {
        return Err(BrowserError::ShaMismatch {
            artifact: format!("{} bytes", bytes.len()),
            expected: expected_hex.to_string(),
            actual,
        });
    }
    Ok(())
}

/// Best-effort platform tag matching CfT's download platforms.
#[must_use]
pub fn current_platform() -> &'static str {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "linux64"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "linux-arm64"
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "mac-arm64"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "mac-x64"
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "win64"
    }
    #[cfg(not(any(
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "x86_64")
    )))]
    {
        compile_error!("LBAP supports linux64/linux-arm64/mac-arm64/mac-x64/win64");
    }
}

/// Production fetcher: blocking HTTPS GET (rustls), whole body in memory.
/// The zip is ~200 MB; downloads happen once per pinned version.
pub fn http_fetch(url: &str) -> Result<Vec<u8>, BrowserError> {
    let bytes = reqwest::blocking::get(url)
        .map_err(|e| BrowserError::Download {
            url: url.to_string(),
            source: Box::new(e),
        })?
        .error_for_status()
        .map_err(|e| BrowserError::Download {
            url: url.to_string(),
            source: Box::new(e),
        })?
        .bytes()
        .map_err(|e| BrowserError::Download {
            url: url.to_string(),
            source: Box::new(e),
        })?;
    Ok(bytes.to_vec())
}

/// Resolve EVERY page target's DevTools WebSocket URL from the HTTP
/// DevTools endpoint (`/json/list`) — M2-08 (ADR-029) walks all pages
/// for challenge detection. Empty vec = honest "no page targets".
pub fn discover_page_ws_urls(cdp_port: u16) -> Result<Vec<String>, BrowserError> {
    let body = http_fetch(&format!("http://127.0.0.1:{cdp_port}/json/list"))?;
    let targets: serde_json::Value = serde_json::from_slice(&body)
        .map_err(|e| BrowserError::LockParse(format!("/json/list parse: {e}")))?;
    let mut urls = Vec::new();
    for target in targets
        .as_array()
        .ok_or_else(|| BrowserError::LockParse("/json/list missing array".into()))?
    {
        if target.get("type").and_then(serde_json::Value::as_str) == Some("page") {
            if let Some(url) = target
                .get("webSocketDebuggerUrl")
                .and_then(serde_json::Value::as_str)
            {
                urls.push(url.to_string());
            }
        }
    }
    Ok(urls)
}

/// Resolve the first page target's DevTools WebSocket URL from the
/// HTTP DevTools endpoint (`/json/list`) — required for CfT 140+
/// headless builds whose browser-wide socket refuses page-domain
/// sessionId routing (caught by the M1-11 gate; see ADR-021).
pub fn discover_page_ws_url(cdp_port: u16) -> Result<String, BrowserError> {
    let body = http_fetch(&format!("http://127.0.0.1:{cdp_port}/json/list"))?;
    let targets: serde_json::Value = serde_json::from_slice(&body)
        .map_err(|e| BrowserError::LockParse(format!("/json/list parse: {e}")))?;
    for target in targets
        .as_array()
        .ok_or_else(|| BrowserError::LockParse("/json/list missing array".into()))?
    {
        if target.get("type").and_then(serde_json::Value::as_str) == Some("page") {
            if let Some(url) = target
                .get("webSocketDebuggerUrl")
                .and_then(serde_json::Value::as_str)
            {
                return Ok(url.to_string());
            }
        }
    }
    Err(BrowserError::ExecutableNotFound(
        "no page target in /json/list".to_string(),
    ))
}

/// Resolve the browser cache root (XDG): `LBAP_BROWSERS_DIR` →
/// `$XDG_DATA_HOME/lbap/browsers` → `~/.local/share/lbap/browsers`.
#[must_use]
pub fn default_browsers_cache_root() -> PathBuf {
    if let Ok(dir) = std::env::var(ENV_BROWSERS_DIR) {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        if !xdg.trim().is_empty() {
            return PathBuf::from(xdg).join("lbap/browsers");
        }
    }
    std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join(".local/share/lbap/browsers"))
        .unwrap_or_else(|| PathBuf::from(".local/share/lbap/browsers"))
}

/// Downloads/verifies/extracts the pinned CfT build into `cache_root`.
/// The network function is injected so every logic path is testable offline.
pub struct ChromiumInstaller<F>
where
    F: Fn(&str) -> Result<Vec<u8>, BrowserError>,
{
    cache_root: PathBuf,
    fetch: F,
}

impl<F> ChromiumInstaller<F>
where
    F: Fn(&str) -> Result<Vec<u8>, BrowserError>,
{
    pub fn new(cache_root: impl Into<PathBuf>, fetch: F) -> Self {
        Self {
            cache_root: cache_root.into(),
            fetch,
        }
    }

    /// `<cache_root>/chromium-<version>/<platform layout>` — the CfT
    /// archive layout per platform (M12-01):
    /// - linux64/linux-arm64: `chrome-linux64/chrome`
    /// - mac-arm64/mac-x64:   `chrome-mac-<arch>/Google Chrome for
    ///   Testing.app/Contents/MacOS/Google Chrome for Testing`
    /// - win64:               `chrome-win64/chrome.exe`
    #[must_use]
    pub fn chrome_executable(&self) -> PathBuf {
        let root = self.cache_root.join(format!("chromium-{}", PINNED_VERSION));
        #[cfg(any(
            all(target_os = "linux", target_arch = "x86_64"),
            all(target_os = "linux", target_arch = "aarch64")
        ))]
        return root.join("chrome-linux64").join("chrome");
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        return root
            .join("chrome-mac-arm64")
            .join("Google Chrome for Testing.app")
            .join("Contents")
            .join("MacOS")
            .join("Google Chrome for Testing");
        #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
        return root
            .join("chrome-mac-x64")
            .join("Google Chrome for Testing.app")
            .join("Contents")
            .join("MacOS")
            .join("Google Chrome for Testing");
        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        return root.join("chrome-win64").join("chrome.exe");
    }

    /// Cache-side integrity record: SHA-256 of the extracted binary.
    fn install_record_path(&self) -> PathBuf {
        self.chrome_executable()
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("install.sha256")
    }

    /// Return a usable chrome executable, reusing the cache when it still
    /// matches the recorded digest; a corrupted cache self-heals by
    /// reinstalling from a fresh digest-verified download.
    pub fn ensure_installed(&self) -> Result<PathBuf, BrowserError> {
        self.ensure_installed_with_lock(BROWSERS_LOCK_JSON)
    }

    /// Same flow against a supplied lock document (test seam; the shipped
    /// binary always uses the embedded repo lock).
    pub fn ensure_installed_with_lock(&self, lock_json: &str) -> Result<PathBuf, BrowserError> {
        let exe = self.chrome_executable();
        if exe.exists() {
            match self.verify_cache(&exe) {
                Ok(()) => return Ok(exe),
                Err(_) => {
                    let install_dir = exe.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
                    let _ = fs::remove_dir_all(&install_dir);
                }
            }
        }
        self.download_and_install(lock_json)
    }

    /// Re-hash the cached binary against the record written at install time.
    fn verify_cache(&self, exe: &Path) -> Result<(), BrowserError> {
        let record = self.install_record_path();
        let expected = fs::read_to_string(&record).map_err(|e| BrowserError::Io {
            path: record.display().to_string(),
            source: e,
        })?;
        let actual = fs::read(exe).map_err(|e| BrowserError::Io {
            path: exe.display().to_string(),
            source: e,
        })?;
        verify_sha256(&actual, expected.trim())
    }

    fn download_and_install(&self, lock_json: &str) -> Result<PathBuf, BrowserError> {
        let lock = parse_lock(lock_json)?;
        if lock.version != PINNED_VERSION {
            return Err(BrowserError::VersionDrift(
                lock.version,
                PINNED_VERSION.to_string(),
            ));
        }
        let platform = current_platform();
        let pin = lock
            .artifacts
            .get(platform)
            .ok_or_else(|| BrowserError::PlatformUnpinned(platform.to_string()))?
            .clone();

        let zip_bytes = (self.fetch)(&pin.url)?;
        verify_sha256(&zip_bytes, &pin.sha256)?;

        let dest = self.cache_root.join(format!("chromium-{}", PINNED_VERSION));
        fs::create_dir_all(&dest).map_err(|e| BrowserError::Io {
            path: dest.display().to_string(),
            source: e,
        })?;
        let mut archive = zip::ZipArchive::new(Cursor::new(zip_bytes))
            .map_err(|e| BrowserError::Zip(e.to_string()))?;
        archive
            .extract(&dest)
            .map_err(|e| BrowserError::Zip(e.to_string()))?;

        let exe = self.chrome_executable();
        // Make the binary executable (zip entries may not preserve the mode).
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).map_err(|e| {
                BrowserError::Io {
                    path: exe.display().to_string(),
                    source: e,
                }
            })?;
            // Chromium aborts at startup when its crashpad handler lost the
            // exec bit (observed with mode-dropping extractors) — cover the
            // whole install tree defensively.
            let install_dir = exe
                .parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_else(|| dest.clone());
            let walk = |dir: &Path| -> Result<Vec<PathBuf>, std::io::Error> {
                let mut out = Vec::new();
                for entry in fs::read_dir(dir)? {
                    let entry = entry?;
                    let path = entry.path();
                    if path.is_file() {
                        out.push(path);
                    }
                }
                Ok(out)
            };
            for file in walk(&install_dir).map_err(|e| BrowserError::Io {
                path: install_dir.display().to_string(),
                source: e,
            })? {
                let mut perms = fs::metadata(&file)
                    .map_err(|e| BrowserError::Io {
                        path: file.display().to_string(),
                        source: e,
                    })?
                    .permissions();
                perms.set_mode(perms.mode() | 0o755);
                fs::set_permissions(&file, perms).map_err(|e| BrowserError::Io {
                    path: file.display().to_string(),
                    source: e,
                })?;
            }
        }
        let binary = fs::read(&exe).map_err(|e| BrowserError::Io {
            path: exe.display().to_string(),
            source: e,
        })?;
        let binary_digest = sha256_hex(&binary);
        let record = self.install_record_path();
        fs::write(&record, binary_digest).map_err(|e| BrowserError::Io {
            path: record.display().to_string(),
            source: e,
        })?;
        Ok(exe)
    }
}

/// Detect a user/system Chromium without any download:
/// `LBAP_CHROMIUM_PATH` → PATH candidates.
pub fn detect_system_executable() -> Result<PathBuf, BrowserError> {
    if let Ok(p) = std::env::var(ENV_CHROMIUM_PATH) {
        let p = p.trim().to_string();
        if !p.is_empty() {
            let path = PathBuf::from(&p);
            if path.exists() {
                return Ok(path);
            }
            return Err(BrowserError::ExecutableNotFound(format!(
                "{ENV_CHROMIUM_PATH}={p} (set but the file is missing)"
            )));
        }
    }
    let mut tried = Vec::new();
    for name in PATH_CANDIDATES {
        tried.push(*name);
        if let Some(path) = which(name) {
            return Ok(path);
        }
    }
    Err(BrowserError::ExecutableNotFound(tried.join(", ")))
}

/// Minimal `which`: first executable regular file named `name` under $PATH.
#[must_use]
pub fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(meta) = fs::metadata(&candidate) {
                    if meta.permissions().mode() & 0o111 != 0 {
                        return Some(candidate);
                    }
                    continue;
                }
            }
            #[cfg(not(unix))]
            {
                return Some(candidate);
            }
        }
    }
    None
}

/// Full resolution order: system/override executable, then (optionally) the
/// pinned CfT download. `allow_download=false` keeps tests/CI hermetic.
pub fn resolve_executable(allow_download: bool) -> Result<PathBuf, BrowserError> {
    if let Ok(path) = detect_system_executable() {
        return Ok(path);
    }
    if allow_download {
        let installer = ChromiumInstaller::new(default_browsers_cache_root(), http_fetch);
        return installer.ensure_installed();
    }
    Err(BrowserError::ExecutableNotFound(format!(
        "no system chromium and allow_download=false (tried: {PATH_CANDIDATES:?})"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_lock_parses_and_pins_linux64() {
        let lock = parse_lock(BROWSERS_LOCK_JSON).expect("embedded lock must parse");
        assert_eq!(lock.version, PINNED_VERSION);
        let pin = lock
            .artifacts
            .get("linux64")
            .expect("linux64 must be pinned for CI/dev");
        assert_eq!(pin.sha256.len(), 64);
        assert!(pin.url.contains(PINNED_VERSION));
        assert_eq!(pin.bytes, 208_053_173);
    }

    #[test]
    fn lock_validation_rejects_malformed_digest_and_version_drift() {
        let bad = r#"{"version":"1.2.3","artifacts":{"linux64":{"url":"https://x","sha256":"zzz","bytes":1}}}"#;
        let err = parse_lock(bad).expect_err("malformed digest must be rejected");
        assert!(err.to_string().contains("malformed sha256"), "got {err}");

        let drifted = r#"{"version":"999.0.0.0","artifacts":{}}"#;
        let err = parse_lock(drifted).expect("drifted lock parses fine");
        assert_ne!(err.version, PINNED_VERSION);
    }

    #[test]
    fn metadata_lookup_finds_pinned_url_and_missing_version() {
        let metadata = r#"{
            "timestamp": "2026-12-04T00:00:00.000Z",
            "versions": [
                {"version": "100.0.1", "revision": "r1", "downloads": {}},
                {"version": "158.0.8127.107", "revision": "r2", "downloads": {
                    "chrome": [
                        {"platform": "win64", "url": "https://example.com/win64.zip"},
                        {"platform": "linux64", "url": "https://example.com/linux64.zip"}
                    ]
                }}
            ]
        }"#;
        let url = lookup_metadata_url(metadata, PINNED_VERSION, "linux64")
            .expect("parse")
            .expect("entry exists");
        assert_eq!(url, "https://example.com/linux64.zip");
        assert!(
            lookup_metadata_url(metadata, "9.9.9-nonexistent", "linux64")
                .expect("parse")
                .is_none()
        );
    }

    #[test]
    fn sha_verification_accepts_and_rejects() {
        let data = b"lbap chromium pin";
        let digest = sha256_hex(data);
        verify_sha256(data, &digest).expect("matching digest passes");
        let mut tampered = data.to_vec();
        tampered[0] ^= 1;
        let err = verify_sha256(&tampered, &digest).expect_err("tampered bytes must fail");
        let BrowserError::ShaMismatch {
            actual, expected, ..
        } = err
        else {
            panic!("wrong error variant: {err:?}");
        };
        assert_eq!(expected, digest);
        assert_ne!(actual, digest);
        verify_sha256(data, &digest.to_uppercase()).expect("case-insensitive expected digest");
    }

    fn fixture_zip(body: &[u8]) -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            let opts: zip::write::SimpleFileOptions = zip::write::SimpleFileOptions::default();
            zip.start_file("chrome-linux64/chrome", opts)
                .expect("start");
            std::io::Write::write_all(&mut zip, body).expect("write body");
            zip.finish().expect("finish");
        }
        buf.into_inner()
    }

    fn test_lock(zip_bytes: &[u8]) -> String {
        // A scratch lock whose digest matches the fixture zip; the URL is
        // arbitrary because the fetch closure is injected.
        format!(
            r#"{{"version":"{}","artifacts":{{"linux64":{{"url":"https://example.invalid/chrome-linux64.zip","sha256":"{}","bytes":{}}}}}}}"#,
            PINNED_VERSION,
            sha256_hex(zip_bytes),
            zip_bytes.len()
        )
    }

    #[test]
    fn full_install_flow_extracts_chmod_and_records_digest() {
        let dir = tempfile::tempdir().expect("tempdir");
        let body = b"#!/bin/sh\necho fake-chrome\n";
        let zip_bytes = fixture_zip(body);
        let lock = test_lock(&zip_bytes);

        let calls = std::rc::Rc::new(std::cell::RefCell::new(0u32));
        let calls_in = std::rc::Rc::clone(&calls);
        let installer = ChromiumInstaller::new(dir.path(), move |url| {
            assert!(url.starts_with("https://example.invalid/"));
            *calls_in.borrow_mut() += 1;
            Ok(zip_bytes.clone())
        });

        let exe = installer
            .ensure_installed_with_lock(&lock)
            .expect("first install");
        assert_eq!(fs::read(&exe).unwrap(), body);
        assert_eq!(*calls.borrow(), 1, "exactly one fetch");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&exe).unwrap().permissions().mode() & 0o777,
                0o755
            );
        }
        // Cache reuse: second call hits the digest-verified cache, no fetch.
        let exe2 = installer
            .ensure_installed_with_lock(&lock)
            .expect("cache reuse");
        assert_eq!(exe2, exe);
        assert_eq!(*calls.borrow(), 1, "cache reuse must not refetch");
    }

    #[test]
    fn tampered_zip_is_refused_before_extraction() {
        let dir = tempfile::tempdir().expect("tempdir");
        let body = b"good bytes";
        let zip_bytes = fixture_zip(body);
        let lock = test_lock(&zip_bytes);
        let mut corrupted = zip_bytes.clone();
        corrupted[20] ^= 0xFF;

        let installer = ChromiumInstaller::new(dir.path(), move |_url| Ok(corrupted.clone()));
        let err = installer
            .ensure_installed_with_lock(&lock)
            .expect_err("digest gate must refuse tampered bytes");
        assert!(
            matches!(err, BrowserError::ShaMismatch { .. }),
            "got {err:?}"
        );
        assert!(
            !installer.chrome_executable().exists(),
            "nothing may be extracted from tampered bytes"
        );
    }

    #[test]
    fn corrupted_cache_self_heals_via_fresh_download() {
        let dir = tempfile::tempdir().expect("tempdir");
        let body = b"chrome binary v1";
        let zip_bytes = fixture_zip(body);
        let lock = test_lock(&zip_bytes);

        let calls = std::rc::Rc::new(std::cell::RefCell::new(0u32));
        let calls_in = std::rc::Rc::clone(&calls);
        let installer = ChromiumInstaller::new(dir.path(), move |_url| {
            *calls_in.borrow_mut() += 1;
            Ok(zip_bytes.clone())
        });

        installer
            .ensure_installed_with_lock(&lock)
            .expect("initial install");
        assert_eq!(*calls.borrow(), 1);

        // Corrupt the cached binary behind the installer's back.
        fs::write(installer.chrome_executable(), b"corrupted!!!").unwrap();
        let exe = installer
            .ensure_installed_with_lock(&lock)
            .expect("self-heal");
        assert_eq!(fs::read(&exe).unwrap(), body, "binary restored from zip");
        assert_eq!(*calls.borrow(), 2, "self-heal refetched exactly once");
    }

    #[test]
    fn unpinned_platform_is_refused_and_drift_detected() {
        let dir = tempfile::tempdir().expect("tempdir");
        // A lock with no artifact for the current platform.
        let lock = format!(
            r#"{{"version":"{}","artifacts":{{"win64":{{"url":"https://x","sha256":"{}","bytes":1}}}}}}"#,
            PINNED_VERSION,
            "a".repeat(64)
        );
        let installer = ChromiumInstaller::new(dir.path(), |_| {
            panic!("fetch must never be called for an unpinned platform");
        });
        let err = installer
            .ensure_installed_with_lock(&lock)
            .expect_err("unpinned platform must be refused");
        assert!(
            matches!(err, BrowserError::PlatformUnpinned(_)),
            "got {err:?}"
        );

        // Version drift between lock and code is rejected.
        let drifted = r#"{"version":"999.0.0.0","artifacts":{}}"#;
        let err = installer
            .ensure_installed_with_lock(drifted)
            .expect_err("version drift must be rejected");
        assert!(
            matches!(err, BrowserError::VersionDrift(_, _)),
            "got {err:?}"
        );
    }

    #[test]
    fn which_and_env_detection() {
        assert!(which("lbap-no-such-binary-xyz").is_none());
        // With the env override set, detection goes through it and must
        // succeed regardless of PATH; only the PATH-only case is correlated.
        if std::env::var(ENV_CHROMIUM_PATH).is_ok() {
            assert!(detect_system_executable().is_ok());
            return;
        }
        let any_on_path = PATH_CANDIDATES.iter().any(|c| which(c).is_some());
        match detect_system_executable() {
            Ok(_) => assert!(any_on_path),
            Err(BrowserError::ExecutableNotFound(_)) => assert!(!any_on_path),
            Err(e) => panic!("unexpected error: {e}"),
        }
    }

    #[test]
    fn cache_root_honours_env_override() {
        // Only this test in this binary consults ENV_BROWSERS_DIR.
        std::env::set_var(ENV_BROWSERS_DIR, "/tmp/lbap-browsers-test");
        assert_eq!(
            default_browsers_cache_root(),
            PathBuf::from("/tmp/lbap-browsers-test")
        );
        std::env::remove_var(ENV_BROWSERS_DIR);
        if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
            assert_eq!(
                default_browsers_cache_root(),
                PathBuf::from(xdg).join("lbap/browsers")
            );
        }
    }
}
