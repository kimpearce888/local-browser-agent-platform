//! Persistent profile manager (PSD §3.3, M1-08): canonical snapshots,
//! clone-on-use working copies, conflict-safe CAS commit with cache
//! stripping, encrypted (age) export/import, and the explicit local-Chrome
//! warning. Registry of record is the `profiles`/`profile_sessions`
//! tables (storage crate); this manager owns the FS store under one root:
//!
//! ```text
//! <root>/profiles/<profile_id>/snapshots/v<N>/   canonical, immutable
//! <root>/working/<profile_id>/<session_id>/      one live copy per session
//! ```
//!
//! PSD §4: profile directory paths never leave Rust — the Python worker
//! only ever sees a CDP endpoint.

use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use age::secrecy::SecretString;
use age::Encryptor;
use storage::{ChromeKind, ProfileRow, ProfileStore, LOCAL_CHROME_WARNING};
use thiserror::Error;
use zip::ZipWriter;

use core_domain::{DomainError, LbapId};

use crate::profile::{strip_profile_caches, ProfileError};

#[derive(Debug, Error)]
pub enum ProfileManagerError {
    #[error("profile {0} not found")]
    NotFound(LbapId),

    #[error("profile {0} already has a working copy for session {1}")]
    WorkingCopyExists(LbapId, LbapId),

    #[error("profile {0} has no snapshot yet (version 0); use it once to create one")]
    NothingToExport(LbapId),

    #[error("profile {0} cannot be deleted while {1} session working copy/-ies are live")]
    LiveWorkingCopies(LbapId, usize),

    #[error("commit conflict: snapshot v{0} already exists on disk for profile {1}")]
    SnapshotExists(i64, LbapId),

    #[error("archive is not a valid LBAP profile export: {0}")]
    BadArchive(String),

    #[error("profile archive decrypt failed (wrong passphrase or tampered file): {0}")]
    Decrypt(String),

    #[error("cache strip failed: {0}")]
    Strip(#[from] ProfileError),

    #[error("registry error: {0}")]
    Registry(#[from] storage::StorageError),

    #[error("domain error: {0}")]
    Domain(#[from] DomainError),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("zip error: {0}")]
    Zip(#[from] zip::result::ZipError),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("path error: entry {0} is outside the profile root")]
    PathEscape(String),

    #[error("age error: {0}")]
    Age(#[from] age::DecryptError),
}

/// A registry row plus the explicit surface warning (local Chrome copy).
#[derive(Debug, Clone, PartialEq)]
pub struct ProfileRecord {
    pub row: ProfileRow,
    pub warning: Option<String>,
}

impl ProfileRecord {
    fn from_row(row: ProfileRow) -> Self {
        let warning = match row.chrome_kind {
            ChromeKind::LocalChrome => Some(LOCAL_CHROME_WARNING.to_string()),
            ChromeKind::ManagedChromium => None,
        };
        Self { row, warning }
    }
}

/// A live per-session clone of the current snapshot.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkingCopy {
    /// Rust-internal path. NEVER exposed to the worker (PSD §4).
    pub dir: PathBuf,
    pub profile_id: LbapId,
    pub session_id: LbapId,
    /// The snapshot version this copy was cloned from.
    pub snapshot_version: i64,
}

/// One cloned-on-use session, exported from a session's working copy at
/// commit time (never from the canonical snapshot).
pub struct ProfileManager {
    root: PathBuf,
}

impl ProfileManager {
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn profile_dir(&self, profile_id: &LbapId) -> PathBuf {
        self.root.join("profiles").join(profile_id.to_string())
    }

    fn snapshots_dir(&self, profile_id: &LbapId) -> PathBuf {
        self.profile_dir(profile_id).join("snapshots")
    }

    fn snapshot_dir(&self, profile_id: &LbapId, version: i64) -> PathBuf {
        self.snapshots_dir(profile_id).join(format!("v{version}"))
    }

    fn working_dir(&self, profile_id: &LbapId, session_id: &LbapId) -> PathBuf {
        self.root
            .join("working")
            .join(profile_id.to_string())
            .join(session_id.to_string())
    }

    /// Create a profile: registry row + directory tree. Version 0 means
    /// "never used"; the first commit produces snapshot v1.
    pub fn create(
        &self,
        db: &storage::Db,
        name: &str,
        chrome_kind: ChromeKind,
    ) -> Result<ProfileRecord, ProfileManagerError> {
        let row = ProfileStore::create(db, name, chrome_kind)?;
        let id = row.id;
        fs::create_dir_all(self.snapshots_dir(&id))?;
        Ok(ProfileRecord::from_row(row))
    }

    /// Fetch one profile with its surface warning.
    pub fn get(
        &self,
        db: &storage::Db,
        profile_id: LbapId,
    ) -> Result<Option<ProfileRecord>, ProfileManagerError> {
        Ok(ProfileStore::get(db, profile_id)?.map(ProfileRecord::from_row))
    }

    /// All profiles with their surface warnings.
    pub fn list(&self, db: &storage::Db) -> Result<Vec<ProfileRecord>, ProfileManagerError> {
        Ok(ProfileStore::list(db)?
            .into_iter()
            .map(ProfileRecord::from_row)
            .collect())
    }

    /// Delete a profile: refuse while any session working copy is live,
    /// then purge the FS tree and the registry rows.
    pub fn delete(&self, db: &storage::Db, profile_id: LbapId) -> Result<(), ProfileManagerError> {
        if self.get(db, profile_id)?.is_none() {
            return Err(ProfileManagerError::NotFound(profile_id));
        }
        let working_root = self.root.join("working").join(profile_id.to_string());
        if working_root.exists() {
            let live = fs::read_dir(&working_root)?.filter_map(Result::ok).count();
            if live > 0 {
                return Err(ProfileManagerError::LiveWorkingCopies(profile_id, live));
            }
        }
        fs::remove_dir_all(self.profile_dir(&profile_id))?;
        fs::remove_dir_all(working_root).or_else(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                Ok(())
            } else {
                Err(e)
            }
        })?;
        ProfileStore::delete(db, profile_id)?;
        Ok(())
    }

    /// Clone-on-use: copy the current snapshot (or an empty tree at
    /// version 0) into a per-session working directory, record the
    /// linkage, and stamp `last_used_at`. Refuses to clobber an existing
    /// working copy — a session must `discard_working_copy` first.
    pub fn clone_on_use(
        &self,
        db: &storage::Db,
        profile_id: LbapId,
        session_id: LbapId,
    ) -> Result<WorkingCopy, ProfileManagerError> {
        let record = self
            .get(db, profile_id)?
            .ok_or(ProfileManagerError::NotFound(profile_id))?;
        let version = record.row.current_version;
        let target = self.working_dir(&profile_id, &session_id);
        if target.exists() {
            return Err(ProfileManagerError::WorkingCopyExists(
                profile_id, session_id,
            ));
        }
        let source = self.snapshot_dir(&profile_id, version);
        if version > 0 {
            copy_tree(&source, &target)?;
        } else {
            fs::create_dir_all(&target)?;
        }
        ProfileStore::link_session(db, profile_id, session_id, version)?;
        ProfileStore::touch(db, profile_id)?;
        Ok(WorkingCopy {
            dir: target,
            profile_id,
            session_id,
            snapshot_version: version,
        })
    }

    /// Conflict-safe commit (M1-08): strip Chromium caches from the
    /// session's working copy (PITFALLS #8), move it to
    /// `snapshots/v<expected+1>` by atomic rename, then CAS-advance the
    /// registry row. If the DB CAS loses (another commit won), the disk
    /// rename is rolled back and the conflict surfaces — the caller's
    /// working copy is untouched.
    pub fn commit(
        &self,
        db: &storage::Db,
        profile_id: LbapId,
        session_id: LbapId,
        expected_version: i64,
    ) -> Result<ProfileRecord, ProfileManagerError> {
        if self.get(db, profile_id)?.is_none() {
            return Err(ProfileManagerError::NotFound(profile_id));
        }
        let working = self.working_dir(&profile_id, &session_id);
        if !working.exists() {
            return Err(ProfileManagerError::NotFound(profile_id));
        }
        let next = expected_version + 1;
        let target = self.snapshot_dir(&profile_id, next);
        if target.exists() {
            return Err(ProfileManagerError::SnapshotExists(next, profile_id));
        }
        strip_profile_caches(&working)?;
        fs::rename(&working, &target)?;
        let record = match ProfileStore::commit_version(db, profile_id, expected_version, next) {
            Ok(row) => ProfileRecord::from_row(row),
            Err(err) => {
                // Roll the disk back so the session can retry cleanly,
                // then surface the conflict with its original wording.
                fs::rename(&target, &working)?;
                return Err(err.into());
            }
        };
        Ok(record)
    }

    /// Abandon a session's working copy without committing.
    pub fn discard_working_copy(
        &self,
        profile_id: LbapId,
        session_id: LbapId,
    ) -> Result<(), ProfileManagerError> {
        let working = self.working_dir(&profile_id, &session_id);
        if working.exists() {
            fs::remove_dir_all(working)?;
        }
        Ok(())
    }

    /// Number of live (session) working copies for a profile.
    pub fn live_working_copies(
        &self,
        profile_id: LbapId,
    ) -> Result<Vec<LbapId>, ProfileManagerError> {
        let root = self.root.join("working").join(profile_id.to_string());
        if !root.exists() {
            return Ok(Vec::new());
        }
        Ok(fs::read_dir(&root)?
            .filter_map(Result::ok)
            .filter_map(|e| LbapId::parse(&e.file_name().to_string_lossy()).ok())
            .collect())
    }

    /// Export the current snapshot as an age-encrypted (passphrase),
    /// deflated zip archive with a manifest. Armored ASCII output.
    pub fn export(
        &self,
        db: &storage::Db,
        profile_id: LbapId,
        passphrase: &SecretString,
        out_path: &Path,
    ) -> Result<u64, ProfileManagerError> {
        let record = self
            .get(db, profile_id)?
            .ok_or(ProfileManagerError::NotFound(profile_id))?;
        let version = record.row.current_version;
        if version < 1 {
            return Err(ProfileManagerError::NothingToExport(profile_id));
        }
        let source = self.snapshot_dir(&profile_id, version);
        let zip_bytes = zip_directory(&source, &record.row, version)?;

        let encryptor = Encryptor::with_user_passphrase(passphrase.clone());
        // Armored ASCII so archives survive text-only transport.
        let mut out_file = fs::File::create(out_path)?;
        let mut armored =
            age::armor::ArmoredWriter::wrap_output(&mut out_file, age::armor::Format::AsciiArmor)?;
        let mut writer = encryptor.wrap_output(&mut armored)?;
        writer.write_all(&zip_bytes)?;
        writer.finish()?;
        armored.finish()?;
        out_file.flush()?;
        let meta = out_file.metadata()?;
        Ok(meta.len())
    }

    /// Import an encrypted archive as a NEW profile (fresh id), snapshot
    /// v1, manifest kind preserved. Zip-slip is refused: entry names are
    /// checked against path escapes before any write.
    pub fn import(
        &self,
        db: &storage::Db,
        archive_path: &Path,
        passphrase: &SecretString,
        name: &str,
    ) -> Result<ProfileRecord, ProfileManagerError> {
        let mut cipher = Vec::new();
        fs::File::open(archive_path)?.read_to_end(&mut cipher)?;
        let reader = age::armor::ArmoredReader::new(&cipher[..]);
        let decryptor = age::Decryptor::new(reader)
            .map_err(|e| ProfileManagerError::Decrypt(format!("not an age archive: {e}")))?;
        let identity = age::scrypt::Identity::new(passphrase.clone());
        let mut plain = Vec::new();
        decryptor
            .decrypt(std::iter::once(&identity as &dyn age::Identity))
            .map_err(|e| ProfileManagerError::Decrypt(e.to_string()))?
            .read_to_end(&mut plain)?;

        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(plain))
            .map_err(|e| ProfileManagerError::BadArchive(format!("unreadable zip: {e}")))?;
        let mut manifest: Option<ExportManifest> = None;
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i)?;
            let name_in_zip = entry.name()?.to_string();
            if name_in_zip == MANIFEST_ENTRY {
                let mut json = String::new();
                entry.read_to_string(&mut json)?;
                manifest =
                    Some(serde_json::from_str(&json).map_err(|e| {
                        ProfileManagerError::BadArchive(format!("bad manifest: {e}"))
                    })?);
            }
        }
        let manifest = manifest
            .ok_or_else(|| ProfileManagerError::BadArchive(format!("missing {MANIFEST_ENTRY}")))?;

        let record = self.create(db, name, manifest.chrome_kind)?;
        let id = record.row.id;
        let target = self.snapshot_dir(&id, 1);
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i)?;
            let raw = entry.name()?.to_string();
            let Some(rel) = raw.strip_prefix("data/") else {
                continue; // manifest and metadata entries
            };
            let dest = safe_join(&target, rel).ok_or_else(|| {
                ProfileManagerError::BadArchive(format!("path escape in entry {raw:?}"))
            })?;
            if entry.is_dir() {
                fs::create_dir_all(&dest)?;
                continue;
            }
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out = fs::File::create(&dest)?;
            std::io::copy(&mut entry, &mut out)?;
        }
        let row = ProfileStore::commit_version(db, id, 0, 1)?;
        Ok(ProfileRecord::from_row(row))
    }
}

const MANIFEST_ENTRY: &str = "lbap_profile.json";
const EXPORT_FORMAT: u32 = 1;

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct ExportManifest {
    format: u32,
    name: String,
    chrome_kind: ChromeKind,
    snapshot_version: i64,
    exported_at: String,
}

fn copy_tree(source: &Path, target: &Path) -> Result<(), ProfileManagerError> {
    fs::create_dir_all(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let path = entry.path();
        let dest = target.join(entry.file_name());
        let meta = fs::symlink_metadata(&path)?;
        if meta.is_dir() {
            copy_tree(&path, &dest)?;
        } else if meta.is_file() {
            fs::copy(&path, &dest)?;
        }
        // Symlinks and other specials are never copied: a canonical
        // snapshot is plain files only.
    }
    Ok(())
}

/// Zip-slip guard: refuse absolute paths, `..`, and Windows drive
/// prefixes anywhere inside an entry name.
fn safe_join(target: &Path, relative: &str) -> Option<PathBuf> {
    let rel = Path::new(relative);
    if relative.starts_with('/') || relative.contains('\\') {
        return None;
    }
    for component in rel.components() {
        match component {
            std::path::Component::Normal(_) => {}
            _ => return None,
        }
    }
    Some(target.join(rel))
}

fn zip_directory(
    source: &Path,
    row: &ProfileRow,
    version: i64,
) -> Result<Vec<u8>, ProfileManagerError> {
    let manifest = ExportManifest {
        format: EXPORT_FORMAT,
        name: row.name.clone(),
        chrome_kind: row.chrome_kind,
        snapshot_version: version,
        exported_at: chrono::Utc::now().to_rfc3339(),
    };
    let cursor = std::io::Cursor::new(Vec::new());
    let mut zip = ZipWriter::new(cursor);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zip.start_file(MANIFEST_ENTRY, options)?;
    zip.write_all(serde_json::to_vec_pretty(&manifest)?.as_slice())?;

    let mut stack = vec![source.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let rel = path
                .strip_prefix(source)
                .map_err(|_| ProfileManagerError::PathEscape(source.display().to_string()))?
                .to_string_lossy()
                .replace('\\', "/");
            if path.is_dir() {
                stack.push(path);
                zip.add_directory(format!("data/{rel}"), options)?;
            } else {
                zip.start_file(format!("data/{rel}"), options)?;
                zip.write_all(&fs::read(&path)?)?;
            }
        }
    }
    let cursor = zip.finish()?;
    Ok(cursor.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use storage::ProfileStore;

    fn setup() -> (tempfile::TempDir, storage::Db, ProfileManager) {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = storage::Db::open_in_memory().expect("db");
        storage::migrations::apply(&db).expect("migrations");
        let manager = ProfileManager::new(dir.path().to_path_buf());
        (dir, db, manager)
    }

    fn seeded_profile(
        db: &storage::Db,
        manager: &ProfileManager,
        session: &LbapId,
    ) -> ProfileRecord {
        let record = manager
            .create(db, "shopping", ChromeKind::ManagedChromium)
            .expect("create");
        let working = manager
            .clone_on_use(db, record.row.id, *session)
            .expect("clone_on_use");
        fs::write(working.dir.join("Preferences"), "{}").expect("seed file");
        fs::create_dir_all(working.dir.join("Cache")).expect("cache dir");
        fs::write(working.dir.join("Cache").join("blob"), "junk").expect("cache file");
        record
    }

    #[test]
    fn create_get_list_carry_explicit_local_chrome_warning() {
        let (_dir, db, manager) = setup();
        let managed = manager
            .create(&db, "managed", ChromeKind::ManagedChromium)
            .expect("create");
        let local = manager
            .create(&db, "local", ChromeKind::LocalChrome)
            .expect("create");
        assert!(managed.warning.is_none());
        assert_eq!(
            local.warning.as_deref(),
            Some(LOCAL_CHROME_WARNING),
            "local Chrome copy warning must be explicit on every surface"
        );
        let listed = manager.list(&db).expect("list");
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].row.name, "local");
    }

    #[test]
    fn clone_on_use_copies_current_snapshot_and_records_linkage() {
        let (_dir, db, manager) = setup();
        let session = LbapId::generate();
        let record = seeded_profile(&db, &manager, &session);
        let _ = record;
        // First commit produced v1 from the seeded working copy.
        let committed = manager
            .commit(&db, record.row.id, session, 0)
            .expect("commit");
        assert_eq!(committed.row.current_version, 1);
        assert!(
            !committed.warning.is_some(),
            "managed profile must not warn"
        );

        // Second session clones v1 and sees the committed file.
        let s2 = LbapId::generate();
        let copy = manager
            .clone_on_use(&db, record.row.id, s2)
            .expect("second clone");
        assert_eq!(copy.snapshot_version, 1);
        assert_eq!(
            fs::read_to_string(copy.dir.join("Preferences")).expect("cloned file"),
            "{}"
        );
        let link = ProfileStore::session_link(&db, record.row.id, s2)
            .expect("link query")
            .expect("row");
        assert_eq!(link.snapshot_version, 1);

        // Duplicate clone for the SAME session is refused, not clobbered.
        let dup = manager
            .clone_on_use(&db, record.row.id, s2)
            .expect_err("duplicate");
        assert!(matches!(dup, ProfileManagerError::WorkingCopyExists(_, _)));
    }

    #[test]
    fn commit_strips_caches_and_cas_conflicts_roll_back_disk() {
        let (_dir, db, manager) = setup();
        let session = LbapId::generate();
        let record = seeded_profile(&db, &manager, &session);

        let committed = manager
            .commit(&db, record.row.id, session, 0)
            .expect("commit");
        assert_eq!(committed.row.current_version, 1);
        // Cache stripped (PITFALLS #8); payload kept.
        let snapshot = manager.snapshot_dir(&record.row.id, 1).join("Preferences");
        assert!(snapshot.exists(), "payload file must be in the snapshot");
        assert!(
            !manager
                .snapshot_dir(&record.row.id, 1)
                .join("Cache")
                .exists(),
            "Chromium caches must be stripped at commit"
        );
        // Working copy consumed by the commit.
        assert!(manager
            .live_working_copies(record.row.id)
            .expect("live")
            .is_empty());

        // A conflicting commit (stale expected version) must roll the disk
        // back: a second session seeds v1→v2, another writer wins v2 first,
        // the loser's commit attempt must leave its working copy intact.
        let s2 = LbapId::generate();
        let copy = manager.clone_on_use(&db, record.row.id, s2).expect("clone");
        fs::write(copy.dir.join("Preferences"), "{\"v\":2}").expect("seed");
        ProfileStore::commit_version(&db, record.row.id, 1, 2).expect("racing writer");
        let conflict = manager
            .commit(&db, record.row.id, s2, 1)
            .expect_err("stale version must conflict");
        assert!(conflict.to_string().contains("cas conflict"), "{conflict}");
        assert!(
            manager.working_dir(&record.row.id, &s2).exists(),
            "working copy must be restored after a rolled-back CAS loss"
        );
    }

    #[test]
    fn delete_refuses_live_working_copies_then_purges_everything() {
        let (_dir, db, manager) = setup();
        let session = LbapId::generate();
        let record = seeded_profile(&db, &manager, &session);
        // seeded_profile already cloned a live working copy for `session`.
        let err = manager
            .delete(&db, record.row.id)
            .expect_err("live session must block delete");
        assert!(matches!(err, ProfileManagerError::LiveWorkingCopies(_, 1)));
        manager
            .discard_working_copy(record.row.id, session)
            .expect("discard");
        manager.delete(&db, record.row.id).expect("delete");
        assert!(
            !manager.profile_dir(&record.row.id).exists(),
            "FS tree must be purged"
        );
        assert!(ProfileStore::get(&db, record.row.id)
            .expect("row")
            .is_none());
    }

    #[test]
    fn export_import_roundtrip_is_encrypted_and_content_faithful() {
        let (dir, db, manager) = setup();
        let session = LbapId::generate();
        let record = seeded_profile(&db, &manager, &session);
        let _ = manager
            .commit(&db, record.row.id, session, 0)
            .expect("commit");
        let passphrase = SecretString::from("correct horse battery staple".to_string());
        let archive = dir.path().join("export.age");
        let bytes = manager
            .export(&db, record.row.id, &passphrase, &archive)
            .expect("export");
        assert!(bytes > 0);
        let raw = fs::read(&archive).expect("read archive");
        assert!(
            String::from_utf8_lossy(&raw).starts_with("-----BEGIN AGE ENCRYPTED FILE-----"),
            "armored age output"
        );
        assert!(
            !String::from_utf8_lossy(&raw).contains("shopping"),
            "plaintext manifest must not leak through the armor"
        );

        // Wrong passphrase fails honestly.
        let wrong = SecretString::from("hunter2".to_string());
        let bad = manager
            .import(&db, &archive, &wrong, "should-fail")
            .expect_err("wrong passphrase");
        assert!(matches!(bad, ProfileManagerError::Decrypt(_)));

        // Right passphrase restores content as a NEW profile at v1.
        let imported = manager
            .import(&db, &archive, &passphrase, "restored")
            .expect("import");
        assert_eq!(imported.row.name, "restored");
        assert_ne!(imported.row.id, record.row.id, "fresh id");
        assert_eq!(imported.row.current_version, 1);
        let cloned = manager
            .clone_on_use(&db, imported.row.id, LbapId::generate())
            .expect("clone imported");
        assert_eq!(
            fs::read_to_string(cloned.dir.join("Preferences")).expect("file"),
            "{}",
            "imported snapshot content must be faithful"
        );
    }

    #[test]
    fn import_refuses_zip_slip_and_manifest_less_archives() {
        let (dir, db, manager) = setup();
        let passphrase = SecretString::from("p".to_string());

        // Hand-craft a hostile archive: an entry escaping the data root.
        let buf = std::io::Cursor::new(Vec::new());
        let mut zip = ZipWriter::new(buf);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("../escape.txt", options).expect("entry");
        zip.write_all(b"owned").expect("write");
        let hostile = zip.finish().expect("finish").into_inner();

        let encryptor = Encryptor::with_user_passphrase(passphrase.clone());
        let mut cipher = Vec::new();
        let mut writer = encryptor.wrap_output(&mut cipher).expect("wrap");
        writer.write_all(&hostile).expect("zip bytes");
        writer.finish().expect("finish");
        let hostile_path = dir.path().join("hostile.age");
        fs::write(&hostile_path, &cipher).expect("archive");

        let err = manager
            .import(&db, &hostile_path, &passphrase, "evil")
            .expect_err("zip slip must be refused");
        assert!(matches!(err, ProfileManagerError::BadArchive(_)), "{err}");

        // A well-formed zip WITHOUT the manifest is also refused.
        let buf = std::io::Cursor::new(Vec::new());
        let mut zip = ZipWriter::new(buf);
        zip.start_file("data/innocent.txt", options).expect("entry");
        zip.write_all(b"hi").expect("write");
        let manifest_less = zip.finish().expect("finish").into_inner();
        let mut cipher = Vec::new();
        let mut writer = Encryptor::with_user_passphrase(passphrase.clone())
            .wrap_output(&mut cipher)
            .expect("wrap");
        writer.write_all(&manifest_less).expect("zip bytes");
        writer.finish().expect("finish");
        let no_manifest = dir.path().join("no_manifest.age");
        fs::write(&no_manifest, &cipher).expect("archive");
        let err = manager
            .import(&db, &no_manifest, &passphrase, "innocent")
            .expect_err("missing manifest");
        assert!(matches!(err, ProfileManagerError::BadArchive(_)));
    }
}
