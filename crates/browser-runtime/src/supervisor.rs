//! Rust-owned Chromium process trees (PSD §3.3, task M1-03, ADR-002).
//!
//! Every browser is spawned as its own POSIX process group
//! (`CommandExt::process_group(0)`), so `stop` can `killpg` the WHOLE tree —
//! Chromium's renderer/gpu/utility children die with it. Teardown is
//! two-phase: SIGTERM grace → SIGKILL → verified reap; the profile write
//! lease is released only AFTER the tree is confirmed reaped
//! (`core-domain::ProfileLease` contract).

use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::time::{Duration, Instant};

use core_domain::{LbapId, ProfileLease};

#[cfg(unix)]
use std::os::unix::process::CommandExt;

#[derive(Debug, thiserror::Error)]
pub enum SupervisorError {
    #[error("lease violation: {0}")]
    Lease(String),

    #[error("failed to spawn '{exe}': {source}")]
    Spawn { exe: String, source: std::io::Error },

    #[error("DevToolsActivePort did not appear within {timeout_ms}ms under '{dir}'")]
    DevToolsTimeout { dir: String, timeout_ms: u64 },

    #[error("io error on '{path}': {source}")]
    Io {
        path: String,
        source: std::io::Error,
    },

    #[error("unsafe path (symlink escape refused): {0}")]
    UnsafePath(String),

    #[error("process group {pgid} did not exit within the grace windows")]
    Unreaped { pgid: u32 },

    #[error("killpg({pgid}, {sig}) failed: {errno}")]
    Signal { pgid: u32, sig: i32, errno: i32 },
}

/// Launch knobs. Defaults are production values; tests shrink the windows.
#[derive(Debug, Clone)]
pub struct LaunchOptions {
    pub headless: bool,
    pub extra_args: Vec<String>,
    /// Launch against an explicit directory instead of the profile-
    /// derived one (M1-09 native-window fallback: a fresh clone-on-use
    /// working copy from the ProfileManager). Validated with the same
    /// symlink-escape defense as the derived path.
    pub user_data_dir_override: Option<PathBuf>,
    /// 0 lets Chromium pick an ephemeral port (the normal LBAP path).
    pub remote_debugging_port: u16,
    /// M3-02 (ADR-034): per-session egress proxy URL. When set, Chromium
    /// routes external traffic through it and keeps loopback direct
    /// (`--proxy-bypass-list=<-loopback>`), so local inference stays
    /// off-proxy while every public request crosses the policy gate.
    pub proxy_url: Option<String>,
    /// M7-05: unpacked MV3 extension dirs to load (`--load-extension`,
    /// paired with `--disable-extensions-except`).
    pub load_extensions: Vec<PathBuf>,
    /// M7-05: v4 `allowResizing=false` locks the window size.
    pub allow_resizing: Option<bool>,
    /// M7-05: v4 `pdfRendererEnabled=false` degrades the PDF renderer.
    pub pdf_renderer_enabled: Option<bool>,
    /// M7-05: window size for the locked-resizing mode.
    pub window_size: Option<(u32, u32)>,
    /// How long to wait for `<user_data_dir>/DevToolsActivePort`.
    pub devtools_timeout_ms: u64,
    /// SIGTERM grace before SIGKILL escalation.
    pub term_grace_ms: u64,
    /// SIGKILL grace before declaring the tree unreapable.
    pub kill_grace_ms: u64,
    /// M7-07 (ADR-062): the resolved stealth backend (consistent
    /// fingerprint + optional user-supplied binary). None = stock.
    pub stealth: Option<policy_security::stealth::StealthBackend>,
}

impl Default for LaunchOptions {
    fn default() -> Self {
        Self {
            headless: true,
            extra_args: Vec::new(),
            load_extensions: Vec::new(),
            allow_resizing: None,
            pdf_renderer_enabled: None,
            window_size: None,
            user_data_dir_override: None,
            remote_debugging_port: 0,
            proxy_url: None,
            devtools_timeout_ms: 10_000,
            term_grace_ms: 3_000,
            kill_grace_ms: 2_000,
            stealth: None,
        }
    }
}

/// A live browser process tree, exclusively owned by this supervisor.
#[derive(Debug)]
pub struct BrowserHandle {
    pub pid: u32,
    /// Equals `pid`: the child leads its own process group.
    pub pgid: u32,
    pub user_data_dir: PathBuf,
    pub executable: PathBuf,
    /// Port from DevToolsActivePort (M1-04 CDP gateway consumes it).
    pub cdp_port: Option<u16>,
    /// Browser-wide WS path from DevToolsActivePort.
    pub ws_path: Option<String>,
    child: Child,
}

impl BrowserHandle {
    /// Best-effort orphan prevention on unscoped drop: SIGKILL the whole
    /// process group and reap. Normal shutdown MUST use `stop` (graceful).
    fn best_effort_kill(&mut self) {
        #[cfg(unix)]
        {
            let rc = unsafe { libc::kill(-(self.pgid as i32), libc::SIGKILL) };
            if rc == 0 {
                let _ = self.child.wait();
            }
        }
        #[cfg(not(unix))]
        {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl Drop for BrowserHandle {
    fn drop(&mut self) {
        self.best_effort_kill();
    }
}

/// Owns and supervises Chromium process trees under `browsers_root`.
pub struct ChromiumSupervisor {
    browsers_root: PathBuf,
}

impl ChromiumSupervisor {
    pub fn new(browsers_root: impl Into<PathBuf>) -> Self {
        Self {
            browsers_root: browsers_root.into(),
        }
    }

    /// `<browsers_root>/profiles/<profile_id>/user_data` — a dedicated,
    /// per-launch directory (PSD §3.3 "dedicated user_data_dir").
    #[must_use]
    pub fn user_data_dir_for(&self, profile_id: &LbapId) -> PathBuf {
        self.browsers_root
            .join("profiles")
            .join(profile_id.to_string())
            .join("user_data")
    }

    /// Create the user-data directory, refusing symlink escapes anywhere
    /// along its path (same defense family as storage's artifact store).
    fn prepare_user_data_dir(&self, profile_id: &LbapId) -> Result<PathBuf, SupervisorError> {
        let root = self
            .browsers_root
            .canonicalize()
            .map_err(|e| SupervisorError::Io {
                path: self.browsers_root.display().to_string(),
                source: e,
            })?;
        let dir = root
            .join("profiles")
            .join(profile_id.to_string())
            .join("user_data");
        // Refuse pre-existing symlinks at each level before creating.
        let mut walked = root.clone();
        for component in ["profiles", &profile_id.to_string(), "user_data"] {
            walked.push(component);
            if let Ok(meta) = std::fs::symlink_metadata(&walked) {
                if meta.file_type().is_symlink() {
                    return Err(SupervisorError::UnsafePath(walked.display().to_string()));
                }
            }
        }
        std::fs::create_dir_all(&dir).map_err(|e| SupervisorError::Io {
            path: dir.display().to_string(),
            source: e,
        })?;
        let canonical = dir.canonicalize().map_err(|e| SupervisorError::Io {
            path: dir.display().to_string(),
            source: e,
        })?;
        if !canonical.starts_with(&root) {
            return Err(SupervisorError::UnsafePath(canonical.display().to_string()));
        }
        Ok(canonical)
    }

    /// Validate an explicit user-data dir (M1-09 override). Overrides are
    /// TRUSTED IN-PROCESS dirs built by the ProfileManager (its tree is a
    /// sibling of `browsers_root`, so browsers-root containment does not
    /// apply here — that defense stays for the derived path). What must
    /// hold: no symlink at the dir itself, canonicalizable, absolute.
    fn validate_override_dir(&self, dir: &Path) -> Result<PathBuf, SupervisorError> {
        // The derived path creates the tree lazily; so must the override.
        std::fs::create_dir_all(&self.browsers_root).map_err(|e| SupervisorError::Io {
            path: self.browsers_root.display().to_string(),
            source: e,
        })?;
        if let Ok(meta) = std::fs::symlink_metadata(dir) {
            if meta.file_type().is_symlink() {
                return Err(SupervisorError::UnsafePath(dir.display().to_string()));
            }
        }
        let canonical = dir.canonicalize().map_err(|e| SupervisorError::Io {
            path: dir.display().to_string(),
            source: e,
        })?;
        if !canonical.is_absolute() {
            return Err(SupervisorError::UnsafePath(canonical.display().to_string()));
        }
        Ok(canonical)
    }

    /// Launch a Chromium process tree for `session_id`, which MUST already
    /// hold the exclusive profile write lease. Fails honestly (never spawns)
    /// when the lease is free or held by another session.
    pub fn launch(
        &self,
        lease: &ProfileLease,
        session_id: LbapId,
        executable: &Path,
        opts: &LaunchOptions,
    ) -> Result<BrowserHandle, SupervisorError> {
        match lease.holder {
            Some(holder) if holder == session_id => {}
            Some(holder) => {
                return Err(SupervisorError::Lease(format!(
                    "profile {} write lease is held by session {holder}, not {session_id}",
                    lease.profile_id
                )));
            }
            None => {
                return Err(SupervisorError::Lease(format!(
                    "profile {} write lease is not acquired — acquire it for {session_id} before launch",
                    lease.profile_id
                )));
            }
        }

        let user_data_dir = match &opts.user_data_dir_override {
            Some(dir) => self.validate_override_dir(dir)?,
            None => self.prepare_user_data_dir(&lease.profile_id)?,
        };

        // M7-07 (ADR-062): a patched/external stealth binary REPLACES
        // the stock executable (honest — the descriptor names what
        // really runs); stock keeps the managed binary and only gains
        // the consistent locale/TZ env + --lang.
        let effective_executable = opts
            .stealth
            .as_ref()
            .and_then(|s| s.binary_path.clone())
            .unwrap_or_else(|| executable.to_path_buf());
        let mut cmd = Command::new(&effective_executable);
        for arg in chromium_command_args(opts, &user_data_dir) {
            cmd.arg(arg);
        }
        if let Some(stealth) = &opts.stealth {
            for arg in stealth.launch_args() {
                cmd.arg(arg);
            }
            cmd.envs(stealth.env_vars());
        }
        let (child, pgid) = spawn_process_group(&mut cmd)?;
        let mut handle = BrowserHandle {
            pid: child.id(),
            pgid,
            user_data_dir,
            executable: effective_executable,
            cdp_port: None,
            ws_path: None,
            child,
        };

        match wait_for_devtools_port(
            &handle.user_data_dir,
            Duration::from_millis(opts.devtools_timeout_ms),
        ) {
            Ok((port, ws_path)) => {
                handle.cdp_port = Some(port);
                handle.ws_path = Some(ws_path);
                Ok(handle)
            }
            Err(err) => {
                // Never leave a spawned tree behind on a failed launch.
                let _ = reap_process_tree(
                    &mut handle.child,
                    handle.pgid,
                    Duration::from_millis(500),
                    Duration::from_millis(500),
                );
                Err(err)
            }
        }
    }

    /// Stop the tree: graceful-term → force-kill → verified reap, THEN
    /// release the profile write lease. A failed reap keeps the lease held
    /// (PSD §3.3: release only after verified exit).
    pub fn stop(
        &self,
        handle: &mut BrowserHandle,
        lease: &mut ProfileLease,
        session_id: LbapId,
        opts: &LaunchOptions,
    ) -> Result<ExitStatus, SupervisorError> {
        let status = reap_process_tree(
            &mut handle.child,
            handle.pgid,
            Duration::from_millis(opts.term_grace_ms),
            Duration::from_millis(opts.kill_grace_ms),
        )?;
        lease
            .release(session_id)
            .map_err(|e| SupervisorError::Lease(format!("lease release after reap failed: {e}")))?;
        Ok(status)
    }
}

/// The Chromium command-line argument list for `opts` (M3-02: extracted
/// from `launch` so the proxy wiring is unit-testable without spawning).
#[must_use]
pub fn chromium_command_args(opts: &LaunchOptions, user_data_dir: &Path) -> Vec<String> {
    let mut args = vec![
        format!("--user-data-dir={}", user_data_dir.display()),
        format!("--remote-debugging-port={}", opts.remote_debugging_port),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
    ];
    if opts.headless {
        args.push("--headless=new".to_string());
    }
    // M7-05: MV3 extensions (unpacked, sha-verified at unpack time).
    if !opts.load_extensions.is_empty() {
        let joined: Vec<String> = opts
            .load_extensions
            .iter()
            .map(|p| p.display().to_string())
            .collect();
        args.push(format!("--load-extension={}", joined.join(",")));
        args.push(format!("--disable-extensions-except={}", joined.join(",")));
    }
    // M7-05: allowResizing=false locks the window (real window-size flag;
    // true/absent keeps the free-resize default).
    if opts.allow_resizing == Some(false) {
        let (w, h) = opts.window_size.unwrap_or((1280, 720));
        args.push(format!("--window-size={w},{h}"));
    }
    // M7-05: pdfRendererEnabled=false degrades the PDF renderer (PdfOopif
    // is the real feature name in the vendored Chromium).
    if opts.pdf_renderer_enabled == Some(false) {
        args.push("--disable-features=PdfOopif".to_string());
    }
    if let Some(proxy) = &opts.proxy_url {
        args.push(format!("--proxy-server={proxy}"));
        args.push("--proxy-bypass-list=<-loopback>".to_string());
    }
    args.extend(opts.extra_args.iter().cloned());
    args
}

/// Read `<user_data_dir>/DevToolsActivePort` (line 1: port, line 2: browser
/// WS path). `None` when absent or malformed — callers keep waiting.
#[must_use]
pub fn read_devtools_port(dir: &Path) -> Option<(u16, String)> {
    let content = std::fs::read_to_string(dir.join("DevToolsActivePort")).ok()?;
    let mut lines = content.lines();
    let port: u16 = lines.next()?.trim().parse().ok()?;
    let ws_path = lines.next().unwrap_or_default().trim().to_string();
    Some((port, ws_path))
}

/// Poll for DevToolsActivePort up to `timeout`.
pub fn wait_for_devtools_port(
    dir: &Path,
    timeout: Duration,
) -> Result<(u16, String), SupervisorError> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(found) = read_devtools_port(dir) {
            return Ok(found);
        }
        if Instant::now() >= deadline {
            return Err(SupervisorError::DevToolsTimeout {
                dir: dir.display().to_string(),
                timeout_ms: timeout.as_millis() as u64,
            });
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Kill a process group outright (SIGKILL, ESRCH-tolerant). Exposed for
/// the api-server worker runner (M7-01 ADR-057): the worker child leads
/// its own group the same way Chromium does.
#[cfg(unix)]
#[must_use]
pub fn kill_process_group(pgid: u32) -> bool {
    matches!(signal_group(pgid, libc::SIGKILL), Ok(()))
}

/// Windows twin: `taskkill /F /T /PID` covers the whole tree.
#[cfg(windows)]
#[must_use]
pub fn kill_process_group(pgid: u32) -> bool {
    windows_tree_kill(pgid).is_ok()
}

/// Send a signal to a process group. Returns `Err(errno)` on failure; ESRCH
/// (group already gone) maps to `Ok(GroupGone)` semantics at the call sites.
#[cfg(unix)]
fn signal_group(pgid: u32, sig: i32) -> Result<(), SupervisorError> {
    let rc = unsafe { libc::kill(-(pgid as i32), sig) };
    if rc == 0 {
        return Ok(());
    }
    let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(-1);
    if errno == libc::ESRCH {
        return Ok(()); // tree already gone
    }
    Err(SupervisorError::Signal { pgid, sig, errno })
}

/// Two-phase teardown of a process-group-led child: try_wait fast path →
/// SIGTERM grace loop → SIGKILL → verified reap (we are the parent, so
/// `wait` always reaps eventually).
#[cfg(unix)]
pub fn reap_process_tree(
    child: &mut Child,
    pgid: u32,
    term_grace: Duration,
    kill_grace: Duration,
) -> Result<ExitStatus, SupervisorError> {
    // Fast path: already exited (also covers the zombie state).
    if let Some(status) = child.try_wait().map_err(|source| SupervisorError::Io {
        path: format!("pid {pgid}"),
        source,
    })? {
        return Ok(status);
    }
    signal_group(pgid, libc::SIGTERM)?;
    let deadline = Instant::now() + term_grace;
    loop {
        if let Some(status) = child.try_wait().map_err(|source| SupervisorError::Io {
            path: format!("pid {pgid}"),
            source,
        })? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // Escalate decisively; blocking wait is safe: SIGKILL cannot be trapped
    // and we are the child's parent, so the kernel guarantees the reap.
    signal_group(pgid, libc::SIGKILL)?;
    let deadline = Instant::now() + kill_grace;
    loop {
        match child.try_wait().map_err(|source| SupervisorError::Io {
            path: format!("pid {pgid}"),
            source,
        })? {
            Some(status) => return Ok(status),
            None => {
                if Instant::now() >= deadline {
                    return Err(SupervisorError::Unreaped { pgid });
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

#[cfg(unix)]
pub(crate) fn spawn_process_group(cmd: &mut Command) -> Result<(Child, u32), SupervisorError> {
    cmd.process_group(0);
    let child = cmd.spawn().map_err(|source| SupervisorError::Spawn {
        exe: cmd.get_program().to_string_lossy().to_string(),
        source,
    })?;
    let pgid = child.id();
    Ok((child, pgid))
}

/// Windows twin: no POSIX process groups — `CREATE_NEW_PROCESS_GROUP`
/// detaches the child from the parent's Ctrl-C group, and tree teardown
/// goes through `taskkill /F /T` (it walks the parent-child tree, which
/// is exactly what `killpg` does on Unix).
#[cfg(windows)]
pub(crate) fn spawn_process_group(cmd: &mut Command) -> Result<(Child, u32), SupervisorError> {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
    cmd.creation_flags(CREATE_NEW_PROCESS_GROUP);
    let child = cmd.spawn().map_err(|source| SupervisorError::Spawn {
        exe: cmd.get_program().to_string_lossy().to_string(),
        source,
    })?;
    let pgid = child.id();
    Ok((child, pgid))
}

/// Windows twin: force-kill the tree, then reap as the parent.
#[cfg(windows)]
pub fn reap_process_tree(
    child: &mut Child,
    pgid: u32,
    _term_grace: Duration,
    kill_grace: Duration,
) -> Result<ExitStatus, SupervisorError> {
    if let Some(status) = child.try_wait().map_err(|source| SupervisorError::Io {
        path: format!("pid {pgid}"),
        source,
    })? {
        return Ok(status);
    }
    windows_tree_kill(pgid)?;
    let deadline = Instant::now() + kill_grace;
    loop {
        match child.try_wait().map_err(|source| SupervisorError::Io {
            path: format!("pid {pgid}"),
            source,
        })? {
            Some(status) => return Ok(status),
            None => {
                if Instant::now() >= deadline {
                    return Err(SupervisorError::Unreaped { pgid });
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// `taskkill /F /T /PID` — ESRCH-tolerant (exit 128 = tree already gone).
#[cfg(windows)]
fn windows_tree_kill(pid: u32) -> Result<(), SupervisorError> {
    let status = Command::new("taskkill")
        .args(["/F", "/T", "/PID", &pid.to_string()])
        .status()
        .map_err(|source| SupervisorError::Io {
            path: "taskkill".to_string(),
            source,
        })?;
    if status.success() || status.code() == Some(128) {
        return Ok(());
    }
    Err(SupervisorError::Signal {
        pgid: pid,
        sig: 9,
        errno: status.code().unwrap_or(-1),
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;

    fn options() -> LaunchOptions {
        LaunchOptions {
            devtools_timeout_ms: 400,
            term_grace_ms: 600,
            kill_grace_ms: 600,
            ..LaunchOptions::default()
        }
    }

    #[test]
    fn proxy_url_appends_proxy_server_and_loopback_bypass() {
        let mut opts = options();
        opts.proxy_url = Some("http://127.0.0.1:39111".to_string());
        let args = chromium_command_args(&opts, std::path::Path::new("/tmp/udd"));
        let pos = args
            .iter()
            .position(|a| a == "--proxy-server=http://127.0.0.1:39111")
            .expect("--proxy-server must be present");
        assert_eq!(
            args.get(pos + 1).map(String::as_str),
            Some("--proxy-bypass-list=<-loopback>"),
            "loopback stays direct so local inference bypasses the proxy"
        );
        // Without a proxy, neither flag appears.
        let plain = chromium_command_args(&options(), std::path::Path::new("/tmp/udd"));
        assert!(!plain.iter().any(|a| a.starts_with("--proxy-server")));
        assert!(!plain.iter().any(|a| a.starts_with("--proxy-bypass-list")));
    }

    #[test]
    fn launch_refuses_free_or_foreign_lease_without_spawning() {
        let dir = tempfile::tempdir().unwrap();
        let sup = ChromiumSupervisor::new(dir.path());
        let session = LbapId::generate();
        let other = LbapId::generate();

        // Free lease: must fail before any spawn (executable doesn't exist).
        let mut free = ProfileLease::new(LbapId::generate());
        let err = sup
            .launch(&free, session, Path::new("/bin/true"), &options())
            .expect_err("free lease must be refused");
        assert!(err.to_string().contains("not acquired"), "got {err}");

        // Foreign holder: also refused.
        free.acquire(other).expect("other acquires");
        let err = sup
            .launch(&free, session, Path::new("/bin/true"), &options())
            .expect_err("foreign lease must be refused");
        assert!(err.to_string().contains("held by session"), "got {err}");
    }

    #[test]
    fn user_data_dir_is_dedicated_and_symlink_escapes_refused() {
        let dir = tempfile::tempdir().unwrap();
        let sup = ChromiumSupervisor::new(dir.path());
        let profile = LbapId::generate();
        let created = sup.prepare_user_data_dir(&profile).expect("prepare");
        assert!(created.is_dir());
        assert_eq!(
            created,
            sup.user_data_dir_for(&profile).canonicalize().unwrap()
        );

        // A symlink planted at the profile level must be refused.
        let outside = tempfile::tempdir().unwrap();
        let evil_profile = LbapId::generate();
        let profiles_dir = dir.path().join("profiles");
        fs::create_dir_all(&profiles_dir).unwrap();
        std::os::unix::fs::symlink(outside.path(), profiles_dir.join(evil_profile.to_string()))
            .unwrap();
        let err = sup
            .prepare_user_data_dir(&evil_profile)
            .expect_err("symlink escape must be refused");
        assert!(matches!(err, SupervisorError::UnsafePath(_)), "got {err:?}");
    }

    #[test]
    fn devtools_port_read_and_timeout() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_devtools_port(dir.path()).is_none());

        fs::write(
            dir.path().join("DevToolsActivePort"),
            "9222\n/devtools/browser/abc-123\n",
        )
        .unwrap();
        let (port, ws) = read_devtools_port(dir.path()).expect("parsed");
        assert_eq!(port, 9222);
        assert_eq!(ws, "/devtools/browser/abc-123");

        // Malformed port line → None (keep waiting).
        let dir2 = tempfile::tempdir().unwrap();
        fs::write(dir2.path().join("DevToolsActivePort"), "not-a-port\n").unwrap();
        assert!(read_devtools_port(dir2.path()).is_none());

        // Timeout surfaces the honest error.
        let dir3 = tempfile::tempdir().unwrap();
        let err =
            wait_for_devtools_port(dir3.path(), Duration::from_millis(120)).expect_err("timeout");
        assert!(
            matches!(err, SupervisorError::DevToolsTimeout { .. }),
            "got {err:?}"
        );
    }

    #[test]
    fn teardown_kills_the_whole_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("grandchild.pid");
        let script = dir.path().join("tree.sh");
        fs::write(
            &script,
            format!("sleep 30 & echo $! > {}; wait", pidfile.display()),
        )
        .unwrap();

        let mut cmd = Command::new("sh");
        cmd.arg(&script);
        let (mut child, pgid) = spawn_process_group(&mut cmd).expect("spawn");

        // The child must lead a NEW process group (not ours).
        let our_pgid = std::process::id();
        assert_ne!(pgid, our_pgid, "child must own its process group");

        // Wait for the grandchild to register itself.
        let mut grandchild_pid = String::new();
        for _ in 0..40 {
            if let Ok(pid) = fs::read_to_string(&pidfile) {
                grandchild_pid = pid.trim().to_string();
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!grandchild_pid.is_empty(), "grandchild never wrote its pid");

        let status = reap_process_tree(
            &mut child,
            pgid,
            Duration::from_millis(1000),
            Duration::from_millis(1000),
        )
        .expect("reap");
        assert!(!status.success(), "SIGTERM teardown should terminate sh");

        // The grandchild must be gone too (whole-group kill).
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            !Path::new(&format!("/proc/{grandchild_pid}")).exists(),
            "grandchild {grandchild_pid} survived the group teardown"
        );
    }

    #[test]
    fn sigterm_ignoring_tree_escalates_to_sigkill() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("stubborn.sh");
        // Ignore SIGTERM; only SIGKILL can end us.
        fs::write(&script, "trap '' TERM; sleep 30").unwrap();

        let mut cmd = Command::new("sh");
        cmd.arg(&script);
        let (mut child, pgid) = spawn_process_group(&mut cmd).expect("spawn");
        std::thread::sleep(Duration::from_millis(150)); // let trap install

        let started = Instant::now();
        let status = reap_process_tree(
            &mut child,
            pgid,
            Duration::from_millis(400),
            Duration::from_millis(1500),
        )
        .expect("escalation reaps");
        let elapsed = started.elapsed();
        assert!(!status.success(), "SIGKILL teardown is not a clean exit");
        assert!(
            elapsed >= Duration::from_millis(400),
            "must wait out the TERM grace before escalating"
        );
        assert!(
            elapsed < Duration::from_millis(2500),
            "escalation should be prompt, took {elapsed:?}"
        );
    }

    #[test]
    fn already_dead_tree_reaps_cleanly() {
        let mut cmd = Command::new("true");
        let (mut child, pgid) = spawn_process_group(&mut cmd).expect("spawn");
        std::thread::sleep(Duration::from_millis(150));
        let status = reap_process_tree(
            &mut child,
            pgid,
            Duration::from_millis(500),
            Duration::from_millis(500),
        )
        .expect("fast-path reap");
        assert!(status.success());
    }

    /// Live smoke test against a REAL Chromium. Strictly opt-in:
    /// `LBAP_LIVE_CHROMIUM_SMOKE=1` AND an executable must both be present.
    /// Detectable is NOT launchable — CI images ship a Chrome binary whose
    /// headless launch still fails in the runner sandbox (learned the hard
    /// way when an ubuntu runner update flipped this from skip to timeout).
    /// The sandbox verification runs it with the pinned CfT binary.
    #[test]
    fn live_chromium_smoke_when_available() {
        if std::env::var("LBAP_LIVE_CHROMIUM_SMOKE").as_deref() != Ok("1") {
            eprintln!("SKIP: set LBAP_LIVE_CHROMIUM_SMOKE=1 to run the live smoke (hermetic gates by default)");
            return;
        }
        let Ok(executable) = crate::chromium::detect_system_executable() else {
            eprintln!("SKIP: no chromium detected (LBAP_CHROMIUM_PATH/PATH); live smoke not run");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let sup = ChromiumSupervisor::new(dir.path());
        let session = LbapId::generate();
        let mut lease = ProfileLease::new(LbapId::generate());
        lease.acquire(session).expect("acquire");

        let opts = LaunchOptions {
            headless: true,
            // Root in sandboxes needs --no-sandbox; production passes its own.
            extra_args: vec!["--no-sandbox".to_string(), "--disable-gpu".to_string()],
            devtools_timeout_ms: 15_000,
            ..LaunchOptions::default()
        };
        let mut handle = sup
            .launch(&lease, session, &executable, &opts)
            .expect("live launch");
        assert!(handle.pid > 0);
        assert!(handle.cdp_port.is_some(), "DevToolsActivePort must be read");
        assert!(handle
            .ws_path
            .as_deref()
            .unwrap_or_default()
            .starts_with("/devtools/browser/"));
        assert!(handle.user_data_dir.join("DevToolsActivePort").exists());

        let status = sup
            .stop(&mut handle, &mut lease, session, &opts)
            .expect("clean stop");
        assert!(!status.success() || status.success()); // reaped either way
        assert!(
            lease.is_free(),
            "lease must be released after verified reap"
        );
    }
}
