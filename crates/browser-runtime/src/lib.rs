//! LBAP v5.0 browser runtime. Rust owns every Chromium process tree and all
//! CDP traffic (ADR-002/ADR-014); this crate grows the supervisor, gateway,
//! and multiplexer in M1. M0 shipped the profile snapshot primitives
//! (deterministic cache stripping); M1-03 added the pinned CfT installer and
//! the process-group supervisor; M1-04 adds the authenticated CDP gateway,
//! scoped capability tokens, and the single screencast multiplexer.
//!
//! `supervisor` is POSIX-only for now (process groups via
//! `CommandExt::process_group` + `killpg`); Windows Job Objects land when a
//! Windows target becomes a supported gate.

pub mod cdp;
pub mod chromium;
pub mod control_lease;
pub mod extensions;
pub mod har;
pub mod input_dispatch;
pub mod native_window;
pub mod nss;
pub mod profile;
pub mod profile_manager;
pub mod recording;
// Portable: POSIX process groups on Unix, taskkill /F /T +
// CREATE_NEW_PROCESS_GROUP twins on Windows (gated inside the module).
pub mod supervisor;

pub use cdp::{
    capability::{allows as scope_allows, CapabilityToken, Scope},
    gateway::{parse_loopback_ws_url, CdpError, CdpGateway, CdpReply, ScopedSender},
    message::{redact, CdpEvent, ScreencastFrame},
    multiplexer::{MultiplexedFrame, MultiplexerError, ScreencastConfig, ScreencastMultiplexer},
};
pub use chromium::{
    default_browsers_cache_root, detect_system_executable, lookup_metadata_url, parse_lock,
    resolve_executable, sha256_hex, verify_sha256, which, ArtifactPin, BrowserError, BrowserLock,
    ChromiumInstaller, BROWSERS_LOCK_JSON, ENV_BROWSERS_DIR, ENV_CHROMIUM_PATH, METADATA_URL,
    PATH_CANDIDATES, PINNED_VERSION,
};
pub use profile::{strip_profile_caches, CACHE_STRIP_DIRS};
pub use profile_manager::{ProfileManager, ProfileManagerError, ProfileRecord, WorkingCopy};
#[cfg(unix)]
pub use supervisor::{
    read_devtools_port, reap_process_tree, wait_for_devtools_port, BrowserHandle,
    ChromiumSupervisor, LaunchOptions, SupervisorError,
};
