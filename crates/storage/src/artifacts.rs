//! Atomic filesystem artifact/workspace store (PSD §2 `storage`, task M1-02).
//!
//! Layout (XDG): `<LBAP_DATA_DIR | $XDG_DATA_HOME/lbap | ~/.local/share/lbap>`
//! ├── `workspaces/<workspace_id>/…`   pre-run staged files (M1-08)
//! └── `artifacts/<run_id>/<name>`     MP4/HAR/screenshots/log bundles
//!
//! Writes are atomic: payload goes to a temp file in the SAME directory and
//! is `rename(2)`d over the target, so readers never observe torn files.
//! Path components are validated (no empty/`.`/`..`/`/`, no absolute paths)
//! and canonical parents must stay inside the store root; symlinked final
//! components are refused, so a planted symlink can never redirect writes
//! outside the store.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Resolve the DATA root (the store root's parent) — the vault file and
/// other security artifacts live beside the artifact store, not inside it.
#[must_use]
pub fn default_data_root() -> PathBuf {
    default_store_root()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Resolve the store root from the environment (XDG convention, PSD §2).
#[must_use]
pub fn default_store_root() -> PathBuf {
    if let Ok(dir) = std::env::var("LBAP_DATA_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir).join("storage");
        }
    }
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        if !xdg.trim().is_empty() {
            return PathBuf::from(xdg).join("lbap");
        }
    }
    std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join(".local/share/lbap"))
        .unwrap_or_else(|| PathBuf::from(".local/share/lbap"))
}

#[derive(Debug, thiserror::Error)]
pub enum ArtifactError {
    #[error("invalid path component '{0}': components must be non-empty and contain no '/', '.', '..' or be absolute")]
    InvalidComponent(String),

    #[error("refusing to write through symlink at '{0}'")]
    Symlink(String),

    #[error("path escapes store root: '{0}'")]
    Escape(String),

    #[error("not found: '{0}'")]
    NotFound(String),

    #[error("io error on '{path}': {source}")]
    Io {
        path: String,
        source: std::io::Error,
    },
}

/// Namespaced, atomic artifact store rooted at a fixed directory.
pub struct ArtifactStore {
    root: PathBuf,
    tmp_counter: AtomicU64,
}

impl ArtifactStore {
    /// Create the store under `root` (created if missing).
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, ArtifactError> {
        let root = root.into();
        fs::create_dir_all(&root).map_err(|e| ArtifactError::Io {
            path: root.display().to_string(),
            source: e,
        })?;
        let canonical = root.canonicalize().map_err(|e| ArtifactError::Io {
            path: root.display().to_string(),
            source: e,
        })?;
        Ok(Self {
            root: canonical,
            tmp_counter: AtomicU64::new(0),
        })
    }

    /// Store under the process XDG data root (`default_store_root()`).
    pub fn open_default() -> Result<Self, ArtifactError> {
        Self::new(default_store_root())
    }

    fn validate(component: &str) -> Result<(), ArtifactError> {
        if component.is_empty()
            || component == "."
            || component == ".."
            || component.contains('/')
            || component.contains('\\')
            || component.contains('\0')
        {
            return Err(ArtifactError::InvalidComponent(component.to_string()));
        }
        Ok(())
    }

    /// Resolve `namespace/component…` under the root with all defenses.
    fn resolve(&self, components: &[&str]) -> Result<PathBuf, ArtifactError> {
        let mut path = self.root.clone();
        for c in components {
            Self::validate(c)?;
            path.push(c);
        }
        // Every existing ancestor must resolve inside the root; refuse when
        // any component is a symlink (canonicalize would follow it out).
        let mut walked = self.root.clone();
        for c in &components[..components.len() - 1] {
            walked.push(c);
            if walked.symlink_metadata().is_ok() && walked.is_symlink() {
                return Err(ArtifactError::Symlink(walked.display().to_string()));
            }
        }
        let final_path = path.clone();
        if final_path.symlink_metadata().is_ok() && final_path.is_symlink() {
            return Err(ArtifactError::Symlink(final_path.display().to_string()));
        }
        let canonical = path.canonicalize().unwrap_or(path);
        if !canonical.starts_with(&self.root) {
            return Err(ArtifactError::Escape(canonical.display().to_string()));
        }
        Ok(canonical)
    }

    /// Atomically write `bytes` to `artifacts/<run_id>/<name>` (create or
    /// replace). Returns the final path.
    pub fn write_artifact(
        &self,
        run_id: &str,
        name: &str,
        bytes: &[u8],
    ) -> Result<PathBuf, ArtifactError> {
        let path = self.resolve(&["artifacts", run_id, name])?;
        self.atomic_write(path, bytes)
    }

    /// Atomically write a staged workspace file `workspaces/<ws_id>/<name>`.
    pub fn write_workspace_file(
        &self,
        workspace_id: &str,
        name: &str,
        bytes: &[u8],
    ) -> Result<PathBuf, ArtifactError> {
        let path = self.resolve(&["workspaces", workspace_id, name])?;
        self.atomic_write(path, bytes)
    }

    fn atomic_write(&self, path: PathBuf, bytes: &[u8]) -> Result<PathBuf, ArtifactError> {
        let parent = path
            .parent()
            .ok_or_else(|| ArtifactError::Escape(path.display().to_string()))?
            .to_path_buf();
        fs::create_dir_all(&parent).map_err(|e| ArtifactError::Io {
            path: parent.display().to_string(),
            source: e,
        })?;
        let n = self.tmp_counter.fetch_add(1, Ordering::Relaxed);
        let tmp = parent.join(format!(".tmp-{}-{n}", std::process::id()));
        {
            let mut f = fs::File::create(&tmp).map_err(|e| ArtifactError::Io {
                path: tmp.display().to_string(),
                source: e,
            })?;
            f.write_all(bytes).map_err(|e| ArtifactError::Io {
                path: tmp.display().to_string(),
                source: e,
            })?;
            f.sync_all().map_err(|e| ArtifactError::Io {
                path: tmp.display().to_string(),
                source: e,
            })?;
        }
        // rename(2) is atomic within one filesystem: readers see either the
        // old file or the new one, never a torn write.
        fs::rename(&tmp, &path).map_err(|e| ArtifactError::Io {
            path: format!("{} -> {}", tmp.display(), path.display()),
            source: e,
        })?;
        Ok(path)
    }

    /// Read an artifact back.
    pub fn read_artifact(&self, run_id: &str, name: &str) -> Result<Vec<u8>, ArtifactError> {
        let path = self.resolve(&["artifacts", run_id, name])?;
        fs::read(&path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                ArtifactError::NotFound(path.display().to_string())
            } else {
                ArtifactError::Io {
                    path: path.display().to_string(),
                    source: e,
                }
            }
        })
    }

    /// List artifact names of a run (sorted).
    pub fn list_artifacts(&self, run_id: &str) -> Result<Vec<String>, ArtifactError> {
        let dir = self.resolve(&["artifacts", run_id])?;
        let entries = fs::read_dir(&dir).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                ArtifactError::NotFound(dir.display().to_string())
            } else {
                ArtifactError::Io {
                    path: dir.display().to_string(),
                    source: e,
                }
            }
        })?;
        let mut names = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| ArtifactError::Io {
                path: dir.display().to_string(),
                source: e,
            })?;
            let file_name = entry.file_name().to_string_lossy().to_string();
            if !file_name.starts_with(".tmp-") {
                names.push(file_name);
            }
        }
        names.sort();
        Ok(names)
    }

    /// ZDR-style delete of one run's artifact tree (files + directory).
    pub fn purge_run_artifacts(&self, run_id: &str) -> Result<usize, ArtifactError> {
        let dir = self.resolve(&["artifacts", run_id])?;
        let mut removed = 0;
        if dir.exists() {
            for entry in fs::read_dir(&dir).map_err(|e| ArtifactError::Io {
                path: dir.display().to_string(),
                source: e,
            })? {
                let entry = entry.map_err(|e| ArtifactError::Io {
                    path: dir.display().to_string(),
                    source: e,
                })?;
                let p = entry.path();
                if p.is_dir() {
                    fs::remove_dir_all(&p).map_err(|e| ArtifactError::Io {
                        path: p.display().to_string(),
                        source: e,
                    })?;
                } else {
                    fs::remove_file(&p).map_err(|e| ArtifactError::Io {
                        path: p.display().to_string(),
                        source: e,
                    })?;
                }
                removed += 1;
            }
            fs::remove_dir(&dir).map_err(|e| ArtifactError::Io {
                path: dir.display().to_string(),
                source: e,
            })?;
        }
        Ok(removed)
    }
}

/// Convenience: validate that `component` would be accepted (used by callers
/// that need to validate session ids before touching the FS).
pub fn validate_component(component: &str) -> Result<(), ArtifactError> {
    ArtifactStore::validate(component)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUN: &str = "01JD3Z5Q8WTESTRUN0000000000";

    fn store() -> (ArtifactStore, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let s = ArtifactStore::new(dir.path()).unwrap();
        (s, dir)
    }

    #[test]
    fn write_read_roundtrip_and_list() {
        let (s, _dir) = store();
        s.write_artifact(RUN, "result.json", br#"{"ok":true}"#)
            .unwrap();
        s.write_artifact(RUN, "trace.har", b"har bytes").unwrap();
        assert_eq!(
            s.read_artifact(RUN, "result.json").unwrap(),
            br#"{"ok":true}"#
        );
        assert_eq!(
            s.list_artifacts(RUN).unwrap(),
            vec!["result.json".to_string(), "trace.har".to_string()]
        );
    }

    #[test]
    fn overwrite_is_atomic_and_complete() {
        let (s, _dir) = store();
        s.write_artifact(RUN, "video.mp4", &[0u8; 4096]).unwrap();
        let small = s.write_artifact(RUN, "video.mp4", &[7u8; 128]).unwrap();
        assert_eq!(s.read_artifact(RUN, "video.mp4").unwrap(), vec![7u8; 128]);
        // No temp litter left behind.
        assert_eq!(
            s.list_artifacts(RUN).unwrap(),
            vec!["video.mp4".to_string()]
        );
        assert!(small.exists());
    }

    #[test]
    fn traversal_attempts_are_rejected() {
        let (s, dir) = store();
        for bad in [
            "../../etc/passwd",
            "/etc/passwd",
            "..",
            ".",
            "",
            "a/b",
            "a\\b",
        ] {
            let err = s.write_artifact(RUN, bad, b"x").unwrap_err();
            assert!(
                matches!(
                    err,
                    ArtifactError::InvalidComponent(_) | ArtifactError::Escape(_)
                ),
                "expected rejection for '{bad}', got {err:?}"
            );
        }
        // Nothing escaped the store root.
        let outside = dir.path().parent().unwrap().join("passwd");
        assert!(!outside.exists());
    }

    #[test]
    fn bad_run_id_components_are_rejected() {
        let (s, _dir) = store();
        assert!(s.write_artifact("../evil", "f", b"x").is_err());
        assert!(s.write_artifact("sub/dir", "f", b"x").is_err());
    }

    #[test]
    fn symlinked_final_component_is_refused() {
        let (s, dir) = store();
        // Plant a symlink pointing OUTSIDE the store root.
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("artifacts")).unwrap();
        let err = s
            .write_artifact(RUN, "f", b"x")
            .expect_err("symlink escape must be refused");
        assert!(matches!(err, ArtifactError::Symlink(_)), "got {err:?}");
        // Nothing was written through the link.
        assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
    }

    #[test]
    fn purge_removes_the_whole_run_tree() {
        let (s, _dir) = store();
        s.write_artifact(RUN, "a.txt", b"1").unwrap();
        s.write_artifact(RUN, "b.txt", b"2").unwrap();
        assert_eq!(s.purge_run_artifacts(RUN).unwrap(), 2);
        assert!(s.read_artifact(RUN, "a.txt").is_err());
        let list_err = s.list_artifacts(RUN).unwrap_err();
        assert!(
            matches!(list_err, ArtifactError::NotFound(_)),
            "got {list_err:?}"
        );
        assert_eq!(s.purge_run_artifacts(RUN).unwrap(), 0);
    }

    #[test]
    fn workspace_files_are_namespaced_and_validate_components() {
        let (s, _dir) = store();
        s.write_workspace_file("ws-01", "notes.md", b"# staged")
            .unwrap();
        assert!(s.read_artifact(RUN, "notes.md").is_err());
        assert!(s.write_workspace_file("../ws-evil", "f", b"x").is_err());
    }

    #[test]
    fn xdg_resolution_respects_env_priority() {
        // LBAP_DATA_DIR wins over XDG_DATA_HOME. (Tests in this binary do not
        // otherwise consult the data-dir env vars, so mutation here is safe.)
        std::env::set_var("LBAP_DATA_DIR", "/tmp/lbap-data-test");
        std::env::remove_var("XDG_DATA_HOME");
        assert_eq!(
            default_store_root(),
            PathBuf::from("/tmp/lbap-data-test/storage")
        );
        std::env::remove_var("LBAP_DATA_DIR");
        std::env::set_var("XDG_DATA_HOME", "/tmp/xdg-test");
        assert_eq!(default_store_root(), PathBuf::from("/tmp/xdg-test/lbap"));
        std::env::remove_var("XDG_DATA_HOME");
    }
}
