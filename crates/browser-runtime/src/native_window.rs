//! "Open Native Chromium Window" fallback (PSD §3.3, M1-09, ADR-019).
//!
//! When WS live viewing is not enough, the operator gets a REAL visible
//! Chromium window. A headless browser has no window to surface, so the
//! fallback launches a fresh visible Chromium against a FRESH clone-on-use
//! working copy of the profile (M1-08) — never the canonical snapshot,
//! never the agent session's working copy (Chromium locks user-data dirs
//! per process). The working copy is Rust-internal (PSD §4) and is
//! discarded when the window closes.

use std::path::Path;

use core_domain::LbapId;
use storage::Db;

use crate::control_lease::Controller;
use crate::profile_manager::{ProfileManager, ProfileManagerError};
use crate::supervisor::{BrowserHandle, ChromiumSupervisor, LaunchOptions};

#[derive(Debug, thiserror::Error)]
pub enum NativeWindowError {
    #[error("profile write lease must be acquired for the window session before launch: {0}")]
    Lease(String),

    #[error("supervisor error: {0}")]
    Supervisor(#[from] crate::supervisor::SupervisorError),

    #[error("profile manager error: {0}")]
    Manager(#[from] ProfileManagerError),
}

/// A live visible Chromium window driving its own profile clone.
#[derive(Debug)]
pub struct NativeWindow {
    pub profile_id: LbapId,
    /// Synthetic session identity for the window (its own clone-on-use
    /// linkage and lease; distinct from the agent's session).
    pub window_session: LbapId,
    /// Rust-internal working-copy directory (PSD §4: never exposed).
    pub working_dir: std::path::PathBuf,
    pub handle: BrowserHandle,
    launch_opts: LaunchOptions,
}

impl NativeWindow {
    /// Open the fallback: clone the current snapshot, launch VISIBLE
    /// Chromium on the clone (its own process group), return the handle.
    ///
    /// # Errors
    /// Profile not found; clone conflicts; supervisor launch failures.
    pub fn open(
        manager: &ProfileManager,
        supervisor: &ChromiumSupervisor,
        db: &Db,
        profile_id: LbapId,
        executable: &Path,
        extra_args: Vec<String>,
    ) -> Result<Self, NativeWindowError> {
        if manager.get(db, profile_id)?.is_none() {
            return Err(ProfileManagerError::NotFound(profile_id).into());
        }
        let window_session = LbapId::generate();
        let working = manager.clone_on_use(db, profile_id, window_session)?;
        let mut lease = core_domain::ProfileLease::new(profile_id);
        lease
            .acquire(window_session)
            .map_err(|e| NativeWindowError::Lease(e.to_string()))?;
        let opts = LaunchOptions {
            headless: false, // the whole point: a VISIBLE window
            extra_args,
            // Launch against the window's own clone, not the profile-
            // derived dir (Chromium locks user-data dirs per process).
            user_data_dir_override: Some(working.dir.clone()),
            ..LaunchOptions::default()
        };
        let handle = supervisor.launch(&lease, window_session, executable, &opts)?;
        Ok(Self {
            profile_id,
            window_session,
            working_dir: working.dir,
            handle,
            launch_opts: opts,
        })
    }

    /// Close the window: graceful process-tree stop, working copy
    /// discarded (linkage rows stay as history).
    ///
    /// # Errors
    /// Supervisor stop failures surface; the working-copy discard is
    /// best-effort after a successful stop.
    pub fn close(
        self,
        manager: &ProfileManager,
        supervisor: &ChromiumSupervisor,
        _db: &Db,
    ) -> Result<(), NativeWindowError> {
        let mut lease = core_domain::ProfileLease::new(self.profile_id);
        lease
            .acquire(self.window_session)
            .map_err(|e| NativeWindowError::Lease(e.to_string()))?;
        let mut handle = self.handle;
        supervisor.stop(
            &mut handle,
            &mut lease,
            self.window_session,
            &self.launch_opts,
        )?;
        manager.discard_working_copy(self.profile_id, self.window_session)?;
        let _ = Controller::Human; // control flips back through ControlLease upstream
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use storage::{migrations, ChromeKind, ProfileStore};

    /// Fake Chromium: records argv, writes a DevToolsActivePort into the
    /// user-data dir, then stays alive so the supervisor owns a real tree.
    fn fake_chromium(dir: &std::path::Path) -> std::path::PathBuf {
        let script = dir.join("fake-chromium.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\n\
             d=\"\"\n\
             for a in \"$@\"; do\n\
               case \"$a\" in --user-data-dir=*) d=\"${a#--user-data-dir=}\";; esac\n\
             done\n\
             printf '%s\\n' \"$@\" > \"$d/args.txt\"\n\
             printf '9223\\n/devtools/browser/native-test\\n' > \"$d/DevToolsActivePort\"\n\
             sleep 30\n",
        )
        .expect("script");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
                .expect("chmod");
        }
        script
    }

    fn setup() -> (tempfile::TempDir, Db, ProfileManager, ChromiumSupervisor) {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Db::open_in_memory().expect("db");
        migrations::apply(&db).expect("migrations");
        let manager = ProfileManager::new(dir.path().join("profile-root"));
        let supervisor = ChromiumSupervisor::new(dir.path().join("browsers"));
        (dir, db, manager, supervisor)
    }

    #[test]
    fn open_launches_visible_chromium_on_a_fresh_clone() {
        let (dir, db, manager, supervisor) = setup();
        let profile = manager
            .create(&db, "native", ChromeKind::ManagedChromium)
            .expect("create");
        // Give the profile a snapshot to clone (commit from a seeded copy).
        let seeder = LbapId::generate();
        let working = manager
            .clone_on_use(&db, profile.row.id, seeder)
            .expect("clone");
        std::fs::write(working.dir.join("Preferences"), "{}").expect("seed");
        manager
            .commit(&db, profile.row.id, seeder, 0)
            .expect("commit");

        let script = fake_chromium(dir.path());
        let window = NativeWindow::open(
            &manager,
            &supervisor,
            &db,
            profile.row.id,
            &script,
            vec!["--no-sandbox".to_string(), "--disable-gpu".to_string()],
        )
        .expect("open");

        // A fresh, distinct clone (not the seeder's, not the snapshot).
        assert_ne!(window.window_session, seeder);
        assert!(
            window.working_dir.join("Preferences").exists(),
            "clone carries the snapshot content"
        );
        assert_eq!(
            window.handle.user_data_dir, window.working_dir,
            "Chromium runs against the window's own clone"
        );
        assert_eq!(window.handle.cdp_port, Some(9223));
        assert!(window.handle.pid > 0);

        // Visible launch: no --headless flag reached the binary.
        let args = std::fs::read_to_string(window.working_dir.join("args.txt")).expect("argv");
        assert!(
            !args.contains("--headless"),
            "native window must be visible"
        );
        assert!(args.contains("--no-first-run"));
        assert!(args.contains("--user-data-dir"));

        // Linkage recorded for the window session; live copy registered.
        let link = ProfileStore::session_link(&db, profile.row.id, window.window_session)
            .expect("link query")
            .expect("row");
        assert_eq!(link.snapshot_version, 1);
        assert_eq!(
            manager
                .live_working_copies(profile.row.id)
                .expect("live")
                .len(),
            1
        );

        // Close: process tree stopped, working copy discarded.
        let working_dir = window.working_dir.clone();
        window.close(&manager, &supervisor, &db).expect("close");
        assert!(!working_dir.exists(), "clone is discarded on close");
        assert!(manager
            .live_working_copies(profile.row.id)
            .expect("live")
            .is_empty());
    }

    #[test]
    fn open_refuses_unknown_profile_and_delete_refuses_live_window() {
        let (dir, db, manager, supervisor) = setup();
        let script = fake_chromium(dir.path());
        let ghost = LbapId::generate();
        let err = NativeWindow::open(&manager, &supervisor, &db, ghost, &script, vec![])
            .expect_err("unknown profile");
        assert!(matches!(
            err,
            NativeWindowError::Manager(ProfileManagerError::NotFound(_))
        ));

        let profile = manager
            .create(&db, "live", ChromeKind::ManagedChromium)
            .expect("create");
        let window =
            NativeWindow::open(&manager, &supervisor, &db, profile.row.id, &script, vec![])
                .expect("open");
        // The live window blocks profile delete (M1-08 safety, honored).
        let blocked = manager
            .delete(&db, profile.row.id)
            .expect_err("live window must block delete");
        assert!(matches!(
            blocked,
            ProfileManagerError::LiveWorkingCopies(_, 1)
        ));
        window.close(&manager, &supervisor, &db).expect("close");
    }
}
