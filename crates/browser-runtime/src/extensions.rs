//! M7-05: MV3 extension unpacking for launch.
//!
//! The registry pins each uploaded zip with a SHA-256. At launch the
//! ENABLED extensions are verified against that pin and unpacked ONCE
//! to `<data_root>/extensions/<id>/` (cache: an existing unpacked
//! manifest short-circuits). Chromium then loads the unpacked dirs via
//! `--load-extension`. Zip-slip entries are rejected; the manifest MUST
//! declare `manifest_version: 3` (honest MV3-only support).

use std::path::Path;

use sha2::{Digest, Sha256};

/// Verify `zip_path` against `expected_sha256` (hex, case-insensitive)
/// and unpack it to `dest` (atomic: staged dir + rename). A previously
/// unpacked `dest/manifest.json` short-circuits (the pin was checked at
/// first unpack).
pub fn verify_and_unpack(
    zip_path: &Path,
    expected_sha256: &str,
    dest: &Path,
) -> Result<(), String> {
    let manifest = dest.join("manifest.json");
    if manifest.is_file() {
        return Ok(()); // cached: pin verified at first unpack
    }
    let bytes = std::fs::read(zip_path).map_err(|e| format!("extension zip unreadable: {e}"))?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let digest = hasher.finalize();
    let got = digest
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    if !got.eq_ignore_ascii_case(expected_sha256.trim()) {
        return Err(format!(
            "extension sha256 mismatch: pinned {expected_sha256}, got {got}"
        ));
    }

    let staging_parent = dest
        .parent()
        .ok_or_else(|| "extension dest has no parent".to_string())?;
    let _ = std::fs::create_dir_all(staging_parent);
    let staging = staging_parent.join(format!(
        ".unpack-{}-{}",
        std::process::id(),
        dest.file_name().and_then(|n| n.to_str()).unwrap_or("ext")
    ));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(|e| format!("staging dir: {e}"))?;

    let file = std::fs::File::open(zip_path).map_err(|e| format!("zip open: {e}"))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("zip open archive: {e}"))?;
    let mut manifest_found = false;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("zip entry {i}: {e}"))?;
        let Some(name) = entry.enclosed_name().map(|p| p.to_path_buf()) else {
            return Err(format!("zip entry {i} escapes the archive (zip-slip)"));
        };
        let out_path = staging.join(&name);
        if entry.is_dir() {
            std::fs::create_dir_all(&out_path).map_err(|e| format!("entry dir: {e}"))?;
            continue;
        }
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("entry parent: {e}"))?;
        }
        let mut out = std::fs::File::create(&out_path)
            .map_err(|e| format!("entry file {}: {e}", name.display()))?;
        std::io::copy(&mut entry, &mut out)
            .map_err(|e| format!("entry copy {}: {e}", name.display()))?;
        if name == std::path::Path::new("manifest.json") {
            manifest_found = true;
        }
    }
    if !manifest_found {
        let _ = std::fs::remove_dir_all(&staging);
        return Err("extension zip has no manifest.json".to_string());
    }
    // MV3 honesty: manifest_version MUST be 3 (read from STAGING —
    // the unpack has not been renamed into dest yet).
    let manifest_text = std::fs::read_to_string(staging.join("manifest.json"))
        .map_err(|e| format!("manifest read: {e}"))?;
    let manifest_json: serde_json::Value =
        serde_json::from_str(&manifest_text).map_err(|e| format!("manifest parse: {e}"))?;
    if manifest_json
        .get("manifest_version")
        .and_then(serde_json::Value::as_i64)
        != Some(3)
    {
        let _ = std::fs::remove_dir_all(&staging);
        return Err("extension is not Manifest V3 (manifest_version != 3)".to_string());
    }
    std::fs::rename(&staging, dest).map_err(|e| format!("unpack rename: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A minimal but REAL MV3 extension zip.
    fn mv3_zip(dir: &Path) -> (PathBuf, String) {
        use std::io::Write;
        let path = dir.join("ext.zip");
        let file = std::fs::File::create(&path).expect("zip file");
        let mut zip = zip::ZipWriter::new(file);
        let opts: zip::write::SimpleFileOptions = Default::default();
        zip.start_file("manifest.json", opts)
            .expect("manifest entry");
        zip.write_all(br#"{"manifest_version": 3, "name": "t", "version": "1.0.0"}"#)
            .expect("manifest bytes");
        zip.start_file("background.js", opts).expect("bg entry");
        zip.write_all(b"// service worker").expect("bg bytes");
        let _ = zip.finish().expect("zip finish");
        let mut hasher = Sha256::new();
        hasher.update(std::fs::read(&path).expect("zip read"));
        let digest = hasher.finalize();
        (
            path,
            digest
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
        )
    }

    #[test]
    fn unpacks_a_verified_mv3_zip_and_caches() {
        let dir = tempfile::tempdir().expect("tmp");
        let (zip_path, sha) = mv3_zip(dir.path());
        let dest = dir.path().join("unpacked");
        verify_and_unpack(&zip_path, &sha, &dest).expect("unpack");
        assert!(dest.join("manifest.json").is_file());
        assert!(dest.join("background.js").is_file());
        // Second call short-circuits on the cache (even with a WRONG
        // sha — the pin was verified when the bytes first landed).
        verify_and_unpack(&zip_path, "deadbeef", &dest).expect("cached unpack");
    }

    #[test]
    fn rejects_a_sha256_mismatch_before_touching_disk() {
        let dir = tempfile::tempdir().expect("tmp");
        let (zip_path, _sha) = mv3_zip(dir.path());
        let dest = dir.path().join("unpacked2");
        let err = verify_and_unpack(&zip_path, "0000", &dest).expect_err("must reject");
        assert!(err.contains("sha256 mismatch"), "{err}");
        assert!(!dest.exists());
    }

    #[test]
    fn rejects_non_mv3_manifests() {
        use std::io::Write;
        let dir = tempfile::tempdir().expect("tmp");
        let zip_path = dir.path().join("mv2.zip");
        let file = std::fs::File::create(&zip_path).expect("zip file");
        let mut zip = zip::ZipWriter::new(file);
        let opts: zip::write::SimpleFileOptions = Default::default();
        zip.start_file("manifest.json", opts).expect("entry");
        zip.write_all(br#"{"manifest_version": 2, "name": "t"}"#)
            .expect("bytes");
        let _ = zip.finish().expect("finish");
        let mut hasher = Sha256::new();
        hasher.update(std::fs::read(&zip_path).expect("read"));
        let digest = hasher.finalize();
        let sha = digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let err = verify_and_unpack(&zip_path, &sha, &dir.path().join("out"))
            .expect_err("must reject MV2");
        assert!(err.contains("Manifest V3"), "{err}");
    }

    #[test]
    fn rejects_zip_slip_entries() {
        use std::io::Write;
        let dir = tempfile::tempdir().expect("tmp");
        let zip_path = dir.path().join("slip.zip");
        let file = std::fs::File::create(&zip_path).expect("zip file");
        let mut zip = zip::ZipWriter::new(file);
        let opts: zip::write::SimpleFileOptions = Default::default();
        zip.start_file("../escape.js", opts).expect("entry");
        zip.write_all(b"boom").expect("bytes");
        let _ = zip.finish().expect("finish");
        let mut hasher = Sha256::new();
        hasher.update(std::fs::read(&zip_path).expect("read"));
        let digest = hasher.finalize();
        let sha = digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let err = verify_and_unpack(&zip_path, &sha, &dir.path().join("out"))
            .expect_err("must reject zip-slip");
        assert!(err.contains("escapes"), "{err}");
    }
}
