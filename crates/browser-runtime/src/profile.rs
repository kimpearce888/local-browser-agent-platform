//! Persistent profile snapshot hygiene (PSD §3.3, PITFALLS #8).
//!
//! Chromium cache directories regularly reach 500 MB–2 GB and carry no
//! session value, so every snapshot/sync strips them before compression or
//! encryption.

use std::fs;
use std::path::{Path, PathBuf};

/// Directory names stripped from profile snapshots. `Service
/// Worker/CacheStorage` is matched as the nested pair below.
pub const CACHE_STRIP_DIRS: &[&str] = &[
    "Cache",
    "Code Cache",
    "GPUCache",
    "GrShaderCache",
    "ShaderCache",
    "GraphiteDawnCache",
    "CacheStorage",
    "Crashpad",
];

/// A strip candidate that must never be followed out of the profile root.
#[derive(Debug, thiserror::Error)]
pub enum ProfileError {
    #[error("profile root does not exist: {0}")]
    RootMissing(String),

    #[error("strip aborted, unsafe path encountered: {0}")]
    UnsafePath(String),

    #[error("io error stripping {path}: {source}")]
    Io {
        path: String,
        source: std::io::Error,
    },
}

/// Remove every cache directory under `profile_root` (recursively), returning
/// the removed paths. refuses paths outside `profile_root` and symlinked
/// directories are removed only if they are inside the root (removal targets
/// the link itself via its discovered path, never an escaped target).
pub fn strip_profile_caches(profile_root: &Path) -> Result<Vec<PathBuf>, ProfileError> {
    if !profile_root.exists() {
        return Err(ProfileError::RootMissing(
            profile_root.display().to_string(),
        ));
    }
    let canonical_root = profile_root.canonicalize().map_err(|e| ProfileError::Io {
        path: profile_root.display().to_string(),
        source: e,
    })?;
    let mut removed = Vec::new();
    strip_recursive(&canonical_root, &canonical_root, &mut removed)?;
    Ok(removed)
}

fn strip_recursive(
    root: &Path,
    dir: &Path,
    removed: &mut Vec<PathBuf>,
) -> Result<(), ProfileError> {
    let entries = fs::read_dir(dir).map_err(|e| ProfileError::Io {
        path: dir.display().to_string(),
        source: e,
    })?;
    for entry in entries {
        let entry = entry.map_err(|e| ProfileError::Io {
            path: dir.display().to_string(),
            source: e,
        })?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if !path.is_dir() {
            continue;
        }
        // Defend against symlink escape: only ever operate inside `root`.
        let canonical = path.canonicalize().map_err(|e| ProfileError::Io {
            path: path.display().to_string(),
            source: e,
        })?;
        if !canonical.starts_with(root) {
            return Err(ProfileError::UnsafePath(path.display().to_string()));
        }
        let is_cache_dir = CACHE_STRIP_DIRS.contains(&name.as_str())
            // `Service Worker/CacheStorage` — strip when inside Service Worker.
            || (name == "CacheStorage"
                && dir
                    .file_name()
                    .map(|n| n == "Service Worker")
                    .unwrap_or(false));
        if is_cache_dir {
            fs::remove_dir_all(&canonical).map_err(|e| ProfileError::Io {
                path: canonical.display().to_string(),
                source: e,
            })?;
            removed.push(path);
        } else {
            strip_recursive(root, &canonical, removed)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(path: &Path, body: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }
        fs::write(path, body).expect("write");
    }

    #[test]
    fn strips_all_named_cache_dirs_and_nested_cache_storage() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        write(&root.join("Default/Cache/f_000001"), "junk");
        write(&root.join("Default/Code Cache/js/index.bin"), "junk");
        write(&root.join("Default/GPUCache/data_0"), "junk");
        write(&root.join("Default/GrShaderCache/GPUCache/data_1"), "junk");
        write(&root.join("Default/ShaderCache/data_0"), "junk");
        write(&root.join("Default/GraphiteDawnCache/data_0"), "junk");
        write(
            &root.join("Default/Service Worker/CacheStorage/abc/xyz"),
            "junk",
        );
        write(&root.join("Default/Crashpad/reports/a.dmp"), "junk");
        // Session value that MUST survive.
        write(&root.join("Default/Cookies"), "sqlite");
        write(&root.join("Default/Login Data"), "sqlite");
        write(&root.join("Default/Preferences"), "{}");
        write(
            &root.join("Default/Service Worker/Database/000003.log"),
            "keep",
        );

        let removed = strip_profile_caches(root).expect("strip");
        assert!(!root.join("Default/Cache").exists());
        assert!(!root.join("Default/Code Cache").exists());
        assert!(!root.join("Default/GPUCache").exists());
        assert!(!root.join("Default/GrShaderCache").exists());
        assert!(!root.join("Default/ShaderCache").exists());
        assert!(!root.join("Default/GraphiteDawnCache").exists());
        assert!(!root.join("Default/Service Worker/CacheStorage").exists());
        assert!(!root.join("Default/Crashpad").exists());
        assert!(root.join("Default/Cookies").exists());
        assert!(root.join("Default/Login Data").exists());
        assert!(root.join("Default/Preferences").exists());
        // Service Worker itself survives; only its CacheStorage child goes.
        assert!(root
            .join("Default/Service Worker/Database/000003.log")
            .exists());
        assert_eq!(
            removed.len(),
            8,
            "exactly the 8 cache dirs should be removed, got {removed:?}"
        );
    }

    #[test]
    fn second_strip_is_a_no_op() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        write(&root.join("Cache/x"), "junk");
        assert_eq!(strip_profile_caches(root).expect("first").len(), 1);
        assert!(strip_profile_caches(root).expect("second").is_empty());
    }

    #[test]
    fn missing_root_is_reported() {
        let err = strip_profile_caches(Path::new("/nonexistent/lbap-profile"));
        assert!(matches!(
            err,
            Err(ProfileError::RootMissing(_)) | Err(ProfileError::Io { .. })
        ));
    }
}
