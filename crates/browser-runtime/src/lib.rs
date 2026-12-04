//! LBAP v5.0 browser runtime. Rust owns every Chromium process tree and all
//! CDP traffic (ADR-002/ADR-003); this crate grows the supervisor, gateway,
//! and multiplexer in M1. M0 shipped the profile snapshot primitives
//! (deterministic cache stripping); M1-03 adds the pinned CfT installer and
//! the process-group supervisor.
//!
//! `supervisor` is POSIX-only for now (process groups via
//! `CommandExt::process_group` + `killpg`); Windows Job Objects land when a
//! Windows target becomes a supported gate.

pub mod chromium;
pub mod profile;
#[cfg(unix)]
pub mod supervisor;

pub use chromium::{
    default_browsers_cache_root, detect_system_executable, lookup_metadata_url, parse_lock,
    resolve_executable, sha256_hex, verify_sha256, which, ArtifactPin, BrowserError, BrowserLock,
    ChromiumInstaller, BROWSERS_LOCK_JSON, ENV_BROWSERS_DIR, ENV_CHROMIUM_PATH, METADATA_URL,
    PATH_CANDIDATES, PINNED_VERSION,
};
pub use profile::{strip_profile_caches, CACHE_STRIP_DIRS};
#[cfg(unix)]
pub use supervisor::{
    read_devtools_port, reap_process_tree, wait_for_devtools_port, BrowserHandle,
    ChromiumSupervisor, LaunchOptions, SupervisorError,
};
