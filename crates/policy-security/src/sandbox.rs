//! Split Sandbox (PSD §3.4, ADR-033): two independent isolation domains.
//!
//! 1. **Chromium** keeps its native sandbox in [`SandboxMode::Restricted`]
//!    (`--no-sandbox` is filtered even if a caller supplies it); launching as
//!    root under Restricted is an honest [`ChromiumDecision::Refused`] — the
//!    PSD forbids silently degrading to a `--no-sandbox` launch. Trusted
//!    Host is an EXPLICIT operator opt-in (`LBAP_SANDBOX_MODE=trusted-host`).
//! 2. **Python REPL worker** gets an independent plan ([`ReplSandboxPlan`]):
//!    scrubbed environment (no real `$HOME`, no SSH agent, no keyring, no
//!    XDG runtime dir), cwd pinned to a writable session workspace, private
//!    tmp, python in `-I` isolated mode, and — when a rootless helper is
//!    available — a real user+mount+PID namespace (`unshare`) or bubblewrap
//!    with read-only runtime binds. A [`ForbiddenSet`] audit refuses any
//!    plan that references the Chromium profile dir, the real home,
//!    `~/.ssh`, or host keyring sockets.
//!
//! Ubuntu 24.04 honesty: when `apparmor_restrict_unprivileged_userns=1`
//! blocks rootless userns and no helper is available, Restricted Chromium
//! launch is refused with the reason — never a silent downgrade.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Operator-chosen sandbox mode. Default: [`SandboxMode::Restricted`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SandboxMode {
    /// Native Chromium sandbox intact; REPL worker isolated per plan.
    #[default]
    Restricted,
    /// Explicit operator opt-out for root/CI environments (`--no-sandbox`
    /// allowed, REPL still gets its scrubbed plan).
    TrustedHost,
}

impl SandboxMode {
    /// Parse `LBAP_SANDBOX_MODE` ("restricted" | "trusted-host").
    ///
    /// Unknown values are an ERROR (callers surface it) — an operator typo
    /// must never silently pick the insecure mode.
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "restricted" => Ok(Self::Restricted),
            "trusted-host" | "trusted_host" => Ok(Self::TrustedHost),
            other => Err(format!(
                "invalid LBAP_SANDBOX_MODE '{other}': use 'restricted' or 'trusted-host'"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Restricted => "restricted",
            Self::TrustedHost => "trusted-host",
        }
    }
}

/// Kernel state of unprivileged user namespaces (Ubuntu 24.04 AppArmor knob).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsernsStatus {
    /// Sysctl absent, or explicitly `0` — rootless userns is allowed.
    Unrestricted,
    /// Sysctl is `1`/`Y` — unprivileged userns is blocked (Ubuntu 24.04
    /// default since 24.04.2 on some images).
    Restricted,
    /// File present but unreadable/unclear value.
    Unknown,
}

/// Read `/proc/sys/kernel/apparmor_restrict_unprivileged_userns`.
///
/// A missing sysctl means the kernel predates the restriction: honest
/// [`UsernsStatus::Unrestricted`], not a guess.
#[must_use]
pub fn detect_userns_status() -> UsernsStatus {
    let path = Path::new("/proc/sys/kernel/apparmor_restrict_unprivileged_userns");
    let Ok(raw) = std::fs::read_to_string(path) else {
        return UsernsStatus::Unrestricted;
    };
    match raw.trim().to_ascii_lowercase().as_str() {
        "0" | "n" | "false" => UsernsStatus::Unrestricted,
        "1" | "y" | "true" => UsernsStatus::Restricted,
        _ => UsernsStatus::Unknown,
    }
}

/// Rootless isolation helpers actually available on this host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Helpers {
    /// `bwrap` (bubblewrap) on PATH — the gold standard for the REPL tier.
    pub bwrap: bool,
    /// `unshare` exists AND a real `unshare -Ur true` exec succeeds.
    pub unshare_userns: bool,
    /// `LBAP_NETD_SOCKET` points at an existing socket (lbap-netd helper).
    pub netd: bool,
}

fn on_path(exec: &str) -> bool {
    let Ok(path) = std::env::var("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| {
        let p = dir.join(exec);
        p.is_file() && is_executable(&p)
    })
}

#[cfg(unix)]
fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p)
        .map(|m| m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(p: &Path) -> bool {
    p.is_file()
}

impl Helpers {
    /// Probe the host. The `unshare` leg runs a REAL
    /// `unshare -Ur true` (5s timeout) — a binary on PATH that cannot
    /// actually create a userns (seccomp, old kernel) must not count.
    /// The `netd` leg performs a REAL authenticated handshake (2s
    /// timeout, ADR-048 §3) — a socket FILE alone must not count
    /// either; only a live `lbap.netd.v1` answer does.
    #[must_use]
    pub fn probe() -> Self {
        let netd_socket = std::env::var("LBAP_NETD_SOCKET")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(|s| PathBuf::from(s.trim()));
        let netd = netd_socket
            .map(|p| crate::netd::probe(&p, std::env::var("LBAP_NETD_TOKEN").ok().as_deref()))
            .unwrap_or(false);
        Self {
            bwrap: on_path("bwrap"),
            unshare_userns: on_path("unshare") && unshare_userns_works(),
            netd,
        }
    }

    /// Any kernel-level helper for the REPL tier.
    #[must_use]
    pub fn any_repl_helper(self) -> bool {
        self.bwrap || self.unshare_userns || self.netd
    }
}

fn unshare_userns_works() -> bool {
    let Ok(mut child) = std::process::Command::new("unshare")
        .args(["-Ur", "true"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return false;
    };
    // Bounded wait; a hung unshare is treated as unavailable.
    for _ in 0..50 {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(100)),
            Err(_) => return false,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    false
}

/// What the caller may pass to the Chromium supervisor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChromiumDecision {
    /// Launch with these args (`--no-sandbox` filtered under Restricted).
    Args(Vec<String>),
    /// Honest refusal — surfaced as a launch failure with this reason.
    Refused(String),
}

/// Decide Chromium launch args for `euid` under `mode`.
///
/// `base_args` are the caller's functional flags (`--headless`,
/// `--window-size`, ...). Under Restricted the decision:
/// - filters `--no-sandbox`/`--disable-setuid-sandbox` even if supplied,
/// - refuses when euid is 0 (native sandbox needs non-root or a userns),
/// - refuses when the kernel blocks rootless userns AND no helper can
///   provide isolation — explicit, never a silent `--no-sandbox` fallback.
#[must_use]
pub fn chromium_launch_decision(
    mode: SandboxMode,
    euid: u32,
    base_args: &[String],
    userns: UsernsStatus,
    helpers: &Helpers,
) -> ChromiumDecision {
    match mode {
        SandboxMode::TrustedHost => {
            let mut args: Vec<String> = base_args.to_vec();
            if euid == 0 && !args.iter().any(|a| a == "--no-sandbox") {
                args.push("--no-sandbox".into());
            }
            ChromiumDecision::Args(args)
        }
        SandboxMode::Restricted => {
            if euid == 0 {
                return ChromiumDecision::Refused(
                    "split-sandbox: Chromium cannot keep its native sandbox as root \
                     (uid 0). Run the control plane as a non-root user, or set \
                     LBAP_SANDBOX_MODE=trusted-host explicitly to accept an \
                     unsandboxed browser."
                        .into(),
                );
            }
            if userns == UsernsStatus::Restricted && !helpers.any_repl_helper() {
                return ChromiumDecision::Refused(
                    "split-sandbox: kernel restricts unprivileged user namespaces \
                     (apparmor_restrict_unprivileged_userns=1) and no rootless \
                     helper (bwrap/unshare/lbap-netd) is available. Install \
                     bubblewrap or set LBAP_SANDBOX_MODE=trusted-host explicitly."
                        .into(),
                );
            }
            let args: Vec<String> = base_args
                .iter()
                .filter(|a| *a != "--no-sandbox" && *a != "--disable-setuid-sandbox")
                .cloned()
                .collect();
            ChromiumDecision::Args(args)
        }
    }
}

/// What must NEVER appear in a REPL plan (PSD §3.4).
#[derive(Debug, Clone, Default)]
pub struct ForbiddenSet {
    /// Real `$HOME` of the control-plane user.
    pub home: Option<PathBuf>,
    /// Chromium profile working dir for the session.
    pub chromium_profile: Option<PathBuf>,
    /// Live host keyring sockets.
    pub keyring_sockets: Vec<PathBuf>,
}

impl ForbiddenSet {
    /// Build from the live environment + the session's profile dir.
    #[must_use]
    pub fn from_env(chromium_profile: Option<PathBuf>) -> Self {
        let home = std::env::var("HOME")
            .ok()
            .filter(|h| !h.is_empty())
            .map(PathBuf::from);
        let mut keyring_sockets = Vec::new();
        if let Ok(runtime) = std::env::var("XDG_RUNTIME_DIR") {
            keyring_sockets.push(PathBuf::from(runtime).join("keyring"));
        }
        keyring_sockets.push(
            PathBuf::from("/run/user")
                .join(euid().to_string())
                .join("keyring"),
        );
        Self {
            home,
            chromium_profile,
            keyring_sockets,
        }
    }

    /// Paths that must not be readable or referenced by the REPL plan.
    pub fn iter(&self) -> impl Iterator<Item = &PathBuf> {
        self.home
            .iter()
            .chain(self.chromium_profile.iter())
            .chain(self.keyring_sockets.iter())
    }
}

/// Effective uid of THIS process (std-only, /proc/self/status).
#[must_use]
pub fn effective_uid() -> u32 {
    euid()
}

fn euid() -> u32 {
    // /proc/self/status Uid: real, effective, saved, fs — std-only.
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines().find_map(|l| {
                l.strip_prefix("Uid:")
                    .map(|rest| rest.split_whitespace().nth(1).and_then(|v| v.parse().ok()))?
            })
        })
        .unwrap_or(0)
}

/// Isolation tier actually granted to the REPL worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplTier {
    /// bubblewrap: full unshare set + read-only runtime binds. Strongest.
    Bubblewrap,
    /// `unshare --user --map-root-user --mount --pid --fork` + private
    /// tmpfs on `/tmp` inside the namespace + scrubbed env.
    UsernsMount,
    /// No kernel helper: scrubbed env, `TMPDIR` pinned to a private dir
    /// inside the workspace, `-I` python. Documented NOT a kernel boundary.
    EnvHardened,
}

/// A fully-audited REPL worker launch plan.
#[derive(Debug, Clone)]
pub struct ReplSandboxPlan {
    pub tier: ReplTier,
    /// Writable session workspace (cwd + only writable path).
    pub workspace: PathBuf,
    /// One-time IPC token file, INSIDE the workspace when present.
    pub ipc_token_file: Option<PathBuf>,
    /// Complete argv (helper prefix included) to spawn the worker.
    pub argv: Vec<String>,
    /// Environment the worker will see (scrubbed + allowlisted).
    pub env: BTreeMap<String, String>,
    /// The forbidden set this plan was audited against.
    pub forbidden: ForbiddenSet,
}

/// Inputs for [`build_repl_plan`].
#[derive(Debug, Clone)]
pub struct ReplSpec {
    /// Python interpreter (host runtime; read-only from the worker's view).
    pub python: PathBuf,
    /// Worker entry script under the host-worker checkout.
    pub worker_script: PathBuf,
    /// Writable per-session workspace (created by the caller).
    pub workspace: PathBuf,
    /// One-time IPC token file path; MUST live inside `workspace` when set.
    pub ipc_token_file: Option<PathBuf>,
    /// M3-02 (ADR-034): per-session egress proxy URL. MUST be a loopback
    /// URL — the plan refuses to point the untrusted plane at a non-
    /// loopback proxy (that would be an exfiltration channel). Injected
    /// as derived env; loopback LLM traffic intentionally does NOT bypass
    /// it (NO_PROXY is not set) so the inference-path gate stays effective.
    pub egress_proxy: Option<String>,
    /// Extra worker args (task json path etc.). Paths must be in-workspace.
    pub extra_args: Vec<String>,
    /// M10-01: session-specific env (IPC socket, CDP URL, model spec…).
    /// AUDITED like every other env value (no forbidden-path references),
    /// and it may NOT override any scrubbed/derived key — the sandbox
    /// invariant is the plan's, not the caller's.
    pub session_env: BTreeMap<String, String>,
    /// M10-01: the read-only runtime root (python checkout/venv). Bound
    /// read-only into the bwrap tier so the interpreter and its venv stay
    /// visible inside the namespace; audited against the forbidden set.
    pub runtime_root: Option<PathBuf>,
}

/// Keys the plan OWNS — a `session_env` entry with any of these names is
/// a plan error (fail closed), never a silent override.
const PLAN_OWNED_ENV_KEYS: &[&str] = &[
    "HOME",
    "TMPDIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "LBAP_EGRESS_PROXY_URL",
    "PYTHONNOUSERSITE",
    "PYTHONDONTWRITEBYTECODE",
];

/// Environment variables the worker may KEEP (allowlist, PSD §3.4).
const REPL_ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "LANG",
    "LC_ALL",
    "LBAP_API_PORT",
    "LBAP_API_BASE_URL",
    "TERM",
];

/// Env vars that leak host identity or sockets — always dropped.
const REPL_ENV_DENYLIST: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "SSH_AUTH_SOCK",
    "SSH_AGENT_PID",
    "GPG_AGENT_INFO",
    "GNUPGHOME",
    "DBUS_SESSION_BUS_ADDRESS",
    "DBUS_SYSTEM_BUS_ADDRESS",
    "XDG_RUNTIME_DIR",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_CACHE_HOME",
    "KDE_FULL_SESSION",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "LBAP_CHROMIUM_PATH",
    "LBAP_DATA_DIR",
    "LBAP_BROWSERS_DIR",
    "LBAP_WORKER_DIR",
];

/// Build an audited REPL plan for `spec`.
///
/// Errors list the audit violations — the caller refuses to spawn.
pub fn build_repl_plan(
    spec: &ReplSpec,
    forbidden: &ForbiddenSet,
) -> Result<ReplSandboxPlan, Vec<String>> {
    let mut errors = Vec::new();
    let workspace = spec.workspace.clone();

    // The workspace must exist and be a directory (caller prepared it).
    if !workspace.is_dir() {
        errors.push(format!(
            "workspace is not a directory: {}",
            workspace.display()
        ));
    }
    // The IPC token file must live INSIDE the workspace (never in $HOME).
    if let Some(token) = &spec.ipc_token_file {
        if !token.starts_with(&workspace) {
            errors.push(format!(
                "ipc token file escapes the workspace: {}",
                token.display()
            ));
        }
    }
    // The egress proxy must be loopback (PSD §3.4); anything else would
    // route the untrusted plane's traffic to a third-party host.
    if let Some(proxy) = &spec.egress_proxy {
        let authority = proxy.strip_prefix("http://").unwrap_or(proxy.as_str());
        let host = authority
            .split('/')
            .next()
            .and_then(|a| a.rsplit_once(':').map(|(h, _)| h))
            .unwrap_or(authority);
        let is_loopback = host
            .parse::<std::net::IpAddr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false);
        if !is_loopback {
            errors.push(format!("egress proxy must be loopback, got '{host}'"));
        }
    }

    // Scrubbed environment: allowlist + workspace-derived vars only.
    let mut env = BTreeMap::new();
    for key in REPL_ENV_ALLOWLIST {
        if let Ok(value) = std::env::var(key) {
            env.insert((*key).to_string(), value);
        }
    }
    // HOME is pinned to the workspace, never the real home.
    env.insert("HOME".into(), workspace.display().to_string());
    env.insert("TMPDIR".into(), workspace.join("tmp").display().to_string());
    env.insert("PYTHONNOUSERSITE".into(), "1".into());
    env.insert("PYTHONDONTWRITEBYTECODE".into(), "1".into());
    // Defense in depth: even if the allowlist drifts, denylisted identity /
    // socket variables never survive into the worker environment.
    for denied in REPL_ENV_DENYLIST {
        if *denied != "HOME" {
            env.remove(*denied);
        }
    }
    // M3-02: the per-session egress proxy is a derived key (scrubbed env
    // still passes it through the plan audit). NO_PROXY is deliberately
    // NOT set: loopback inference traffic must cross the path gate.
    if let Some(proxy) = &spec.egress_proxy {
        env.insert("HTTP_PROXY".into(), proxy.clone());
        env.insert("HTTPS_PROXY".into(), proxy.clone());
        env.insert("ALL_PROXY".into(), proxy.clone());
        env.insert("LBAP_EGRESS_PROXY_URL".into(), proxy.clone());
    }
    // M10-01: audited session env. A plan-owned key is a REFUSAL, not an
    // override; every value is audited against the forbidden set just
    // like the derived keys below.
    for key in spec.session_env.keys() {
        if PLAN_OWNED_ENV_KEYS.contains(&key.as_str()) {
            errors.push(format!(
                "session_env may not override plan-owned key '{key}'"
            ));
        }
        if REPL_ENV_DENYLIST.contains(&key.as_str()) && key != "HOME" {
            errors.push(format!("session_env may not set denylisted key '{key}'"));
        }
    }
    env.extend(spec.session_env.clone());
    // The runtime root is read-only runtime, never worker-accessible
    // state: audit it against the forbidden set too.
    if let Some(root) = &spec.runtime_root {
        if forbidden.iter().any(|p| {
            root.display()
                .to_string()
                .contains(&p.display().to_string())
        }) {
            errors.push(format!(
                "runtime_root references a forbidden path: {}",
                root.display()
            ));
        }
    }

    // Audit BEFORE constructing argv: no forbidden path may leak through
    // the environment or the argv (PSD: zero access, not merely hidden).
    let argv_owned = plan_argv(spec, &workspace, forbidden, &mut errors);
    for (key, value) in &env {
        if forbidden.iter().any(|p| value_contains_path(value, p)) {
            errors.push(format!("env '{key}' references a forbidden path"));
        }
    }

    if errors.is_empty() {
        Ok(ReplSandboxPlan {
            tier: repl_tier(&Helpers::probe()),
            workspace,
            ipc_token_file: spec.ipc_token_file.clone(),
            argv: argv_owned,
            env,
            forbidden: forbidden.clone(),
        })
    } else {
        Err(errors)
    }
}

fn plan_argv(
    spec: &ReplSpec,
    workspace: &Path,
    forbidden: &ForbiddenSet,
    errors: &mut Vec<String>,
) -> Vec<String> {
    let worker = spec.worker_script.display().to_string();
    let python = spec.python.display().to_string();
    let mut errors_local = Vec::new();
    for path in std::iter::once(&worker)
        .chain(spec.extra_args.iter())
        .chain(std::iter::once(&python))
    {
        if forbidden
            .iter()
            .any(|p| path.contains(&p.display().to_string()))
        {
            errors_local.push(format!("argv references a forbidden path: {path}"));
        }
    }
    if !workspace.join("tmp").exists() {
        // Caller pre-creates it; a missing private tmp is a plan error so
        // the audit never silently downgrades to host /tmp.
        if std::fs::create_dir_all(workspace.join("tmp")).is_err() {
            errors_local.push(format!(
                "cannot prepare private tmp in workspace {}",
                workspace.display()
            ));
        }
    }
    errors.append(&mut errors_local);

    let helpers = Helpers::probe();
    if helpers.bwrap {
        // Gold tier: read-only runtime, private tmp, writable workspace.
        let mut argv = vec![
            "bwrap".into(),
            "--unshare-all".into(),
            // M10-01: the worker plane is network-bound BY DESIGN (CDP to
            // the session browser + the egress policy gateway). The file
            // namespace stays isolated; egress policy lives in the
            // gateway, not in netns isolation.
            "--share-net".into(),
            "--die-with-parent".into(),
            "--ro-bind".into(),
            "/usr".into(),
            "/usr".into(),
            "--ro-bind".into(),
            "/lib".into(),
            "/lib".into(),
            "--ro-bind".into(),
            "/lib64".into(),
            "/lib64".into(),
            "--proc".into(),
            "/proc".into(),
            "--dev".into(),
            "/dev".into(),
            "--tmpfs".into(),
            "/tmp".into(),
            "--bind".into(),
            workspace.display().to_string(),
            workspace.display().to_string(),
        ];
        // M10-01: the interpreter + venv live under the runtime root —
        // read-only inside the namespace so the gold tier can actually
        // exec them (the workspace stays the ONLY writable bind).
        if let Some(root) = &spec.runtime_root {
            let root_s = root.display().to_string();
            argv.push("--ro-bind".into());
            argv.push(root_s.clone());
            argv.push(root_s);
        }
        argv.push("--".into());
        argv.push(python.clone());
        argv.push("-I".into());
        argv.push(worker.clone());
        argv.extend(spec.extra_args.iter().cloned());
        argv
    } else if helpers.unshare_userns {
        // Real user+mount+PID namespace; private tmpfs INSIDE the ns.
        let inner = format!(
            "mount -t tmpfs -o mode=1777,nosuid,nodev tmpfs /tmp 2>/dev/null; exec {} -I {} {}",
            shell_quote(&python),
            shell_quote(&worker),
            shell_quote_args(&spec.extra_args),
        );
        vec![
            "unshare".into(),
            "--user".into(),
            "--map-root-user".into(),
            "--mount".into(),
            "--pid".into(),
            "--fork".into(),
            "--".into(),
            "sh".into(),
            "-c".into(),
            inner,
        ]
    } else {
        // Honest downgrade INSIDE the plan tier (still audited + scrubbed);
        // the tier is surfaced so callers can report it.
        let mut argv = vec![python.clone(), "-I".into(), worker.clone()];
        argv.extend(spec.extra_args.iter().cloned());
        argv
    }
}

fn repl_tier(helpers: &Helpers) -> ReplTier {
    if helpers.bwrap {
        ReplTier::Bubblewrap
    } else if helpers.unshare_userns {
        ReplTier::UsernsMount
    } else {
        ReplTier::EnvHardened
    }
}

fn value_contains_path(value: &str, path: &Path) -> bool {
    let p = path.display().to_string();
    !p.is_empty() && value.contains(&p)
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn shell_quote_args(args: &[String]) -> String {
    args.iter()
        .map(|a| shell_quote(a))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn mode_parse_is_strict() {
        assert_eq!(
            SandboxMode::parse("restricted").unwrap(),
            SandboxMode::Restricted
        );
        assert_eq!(SandboxMode::parse("").unwrap(), SandboxMode::Restricted);
        assert_eq!(
            SandboxMode::parse("trusted-host").unwrap(),
            SandboxMode::TrustedHost
        );
        assert!(SandboxMode::parse("trustedhost").is_err());
        assert!(SandboxMode::parse("TRUSTED-HOST").unwrap() == SandboxMode::TrustedHost);
    }

    #[test]
    fn userns_detection_matches_procfs() {
        let expected =
            match std::fs::read_to_string("/proc/sys/kernel/apparmor_restrict_unprivileged_userns")
            {
                Err(_) => UsernsStatus::Unrestricted,
                Ok(raw) => match raw.trim() {
                    "0" => UsernsStatus::Unrestricted,
                    "1" => UsernsStatus::Restricted,
                    _ => UsernsStatus::Unknown,
                },
            };
        assert_eq!(detect_userns_status(), expected);
    }

    #[test]
    fn chromium_restricted_refuses_root_and_filters_no_sandbox() {
        let base = args(&["--headless", "--no-sandbox", "--window-size=1280,720"]);
        let decision = chromium_launch_decision(
            SandboxMode::Restricted,
            0,
            &base,
            detect_userns_status(),
            &Helpers::probe(),
        );
        match decision {
            ChromiumDecision::Refused(reason) => {
                assert!(reason.contains("native sandbox"), "{reason}");
                assert!(reason.contains("trusted-host"), "{reason}");
            }
            other => panic!("root under Restricted must be refused, got {other:?}"),
        }

        let decision = chromium_launch_decision(
            SandboxMode::Restricted,
            1000,
            &base,
            UsernsStatus::Unrestricted,
            &Helpers::probe(),
        );
        match decision {
            ChromiumDecision::Args(args) => {
                assert!(!args.iter().any(|a| a == "--no-sandbox"));
                assert!(args.contains(&"--headless".to_string()));
            }
            other => panic!("non-root unrestricted must launch, got {other:?}"),
        }
    }

    #[test]
    fn chromium_restricted_refuses_restricted_userns_without_helper() {
        let decision = chromium_launch_decision(
            SandboxMode::Restricted,
            1000,
            &[],
            UsernsStatus::Restricted,
            &Helpers {
                bwrap: false,
                unshare_userns: false,
                netd: false,
            },
        );
        match decision {
            ChromiumDecision::Refused(reason) => {
                assert!(
                    reason.contains("apparmor_restrict_unprivileged_userns"),
                    "{reason}"
                );
            }
            other => panic!("restricted userns + no helper must be refused, got {other:?}"),
        }
    }

    #[test]
    fn chromium_trusted_host_is_explicit_and_adds_no_sandbox_for_root() {
        let decision = chromium_launch_decision(
            SandboxMode::TrustedHost,
            0,
            &args(&["--headless"]),
            UsernsStatus::Unrestricted,
            &Helpers::probe(),
        );
        match decision {
            ChromiumDecision::Args(args) => {
                assert!(args.contains(&"--no-sandbox".to_string()));
            }
            other => panic!("trusted host must launch, got {other:?}"),
        }
    }

    #[test]
    fn forbidden_set_never_points_outside_host_facts() {
        let forbidden = ForbiddenSet::from_env(Some(PathBuf::from("/tmp/profile-X")));
        if let Ok(home) = std::env::var("HOME") {
            if !home.is_empty() {
                assert!(forbidden
                    .home
                    .as_deref()
                    .is_some_and(|h| h == Path::new(home.as_str())));
            }
        }
        assert!(forbidden
            .chromium_profile
            .as_deref()
            .is_some_and(|p| p == Path::new("/tmp/profile-X")));
    }

    #[test]
    fn repl_plan_audit_refuses_forbidden_paths() {
        let workspace = std::env::temp_dir().join("lbap-sandbox-audit-ok");
        let _ = std::fs::create_dir_all(workspace.join("tmp"));
        let spec = ReplSpec {
            python: PathBuf::from("python3"),
            worker_script: PathBuf::from("/opt/lbap/host_worker/serve.py"),
            workspace: workspace.clone(),
            ipc_token_file: None,
            egress_proxy: None,
            extra_args: vec![],

            session_env: Default::default(),
            runtime_root: None,
        };
        // A plan referencing the (synthetic) profile dir must be refused.
        let forbidden = ForbiddenSet::from_env(Some(PathBuf::from("/opt/lbap/host_worker")));
        let err = build_repl_plan(&spec, &forbidden).expect_err("must refuse");
        assert!(err.iter().any(|e| e.contains("forbidden")), "{err:?}");

        // With a clean forbidden set the plan builds.
        let forbidden = ForbiddenSet::default();
        let plan = build_repl_plan(&spec, &forbidden).expect("clean plan");
        let joined = plan.argv.join(" ");
        assert!(joined.contains(" -I "), "{joined}");
    }

    #[test]
    fn repl_plan_env_is_scrubbed() {
        let workspace = std::env::temp_dir().join("lbap-sandbox-scrub");
        let _ = std::fs::create_dir_all(workspace.join("tmp"));
        let spec = ReplSpec {
            python: PathBuf::from("python3"),
            worker_script: PathBuf::from("/opt/lbap/host_worker/serve.py"),
            workspace: workspace.clone(),
            ipc_token_file: None,
            egress_proxy: None,
            extra_args: vec![],

            session_env: Default::default(),
            runtime_root: None,
        };
        let plan = build_repl_plan(&spec, &ForbiddenSet::default()).expect("plan");
        let home = plan.env.get("HOME").expect("HOME pinned");
        assert_eq!(
            Path::new(home),
            workspace.as_path(),
            "HOME must be the workspace"
        );
        assert_eq!(
            plan.env.get("TMPDIR").map(String::as_str),
            Some(workspace.join("tmp").display().to_string().as_str())
        );
        for denied in REPL_ENV_DENYLIST {
            if *denied == "HOME" {
                continue; // pinned, not inherited
            }
            assert!(!plan.env.contains_key(*denied), "{denied} must be scrubbed");
        }
    }

    #[test]
    fn repl_plan_tier_matches_helpers() {
        let workspace = std::env::temp_dir().join("lbap-sandbox-tier");
        let _ = std::fs::create_dir_all(workspace.join("tmp"));
        let spec = ReplSpec {
            python: PathBuf::from("python3"),
            worker_script: PathBuf::from("/opt/lbap/host_worker/serve.py"),
            workspace,
            ipc_token_file: None,
            egress_proxy: None,
            extra_args: vec![],

            session_env: Default::default(),
            runtime_root: None,
        };
        let plan = build_repl_plan(&spec, &ForbiddenSet::default()).expect("plan");
        let helpers = Helpers::probe();
        let expected = if helpers.bwrap {
            ReplTier::Bubblewrap
        } else if helpers.unshare_userns {
            ReplTier::UsernsMount
        } else {
            ReplTier::EnvHardened
        };
        assert_eq!(plan.tier, expected);
        if plan.tier == ReplTier::UsernsMount {
            assert_eq!(plan.argv[0], "unshare");
            assert!(plan.argv.contains(&"--user".to_string()));
        }
    }
}
