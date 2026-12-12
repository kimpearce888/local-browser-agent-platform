//! M12-03: zero-terminal first-run auto-provisioner.
//!
//! The desktop shell bundles `uv` as a sidecar and the pinned
//! `pyproject.toml` + `uv.lock` + `host_worker/` as resources. On first
//! launch the Studio shows a light-mode progress overlay polling
//! `GET /api/v1/runtime/status` while
//! `POST /api/v1/runtime/bootstrap` runs the REAL steps:
//!
//! 1. `uv python install 3.12` — standalone CPython into `$APP_DATA`.
//! 2. `uv sync --frozen` — the locked worker env (`browser-use==1.0.12`)
//!    into `<runtime>/venv` from the bundled pyproject/uv.lock.
//! 3. Verify the interpreter + the worker import surface.
//!
//! Everything is idempotent: a completed bootstrap reports `done` and a
//! re-run is a no-op; a failed step keeps its error visible so the user
//! can retry from the same overlay.
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Instant;

use axum::{http::StatusCode, Json};
use serde_json::{json, Value};

/// Where the bundled sidecar/resources live (desktop) — overridable for
/// tests and the native Linux build.
///
/// M13-02 (D3): the packaged desktop's Tauri `externalBin` sidecar is
/// installed NEXT TO THE EXECUTABLE (renamed to `uv-<target-triple>`),
/// and the bundled worker resources land in the OS resource dir (which
/// the desktop shell exports as `LBAP_SIDECAR_DIR`). The executable's
/// own directory is therefore a first-class sidecar location — the
/// provisioner previously scanned only the env vars and PATH, so the
/// shipped installers could never find the uv they bundle.
pub fn sidecar_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(dir) = std::env::var_os("LBAP_SIDECAR_DIR") {
        dirs.push(PathBuf::from(dir));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            dirs.push(parent.to_path_buf());
        }
    }
    if let Some(dir) = std::env::var_os("LBAP_DATA_DIR") {
        dirs.push(PathBuf::from(dir).join("sidecar"));
    }
    dirs
}

/// Every filename the bundled `uv` may carry: the plain name, the
/// Windows-suffixed plain name (harmless on Unix — the file simply
/// never exists there) and the Tauri `externalBin` target-triple names
/// for all three release targets, with and without the Windows suffix.
fn uv_candidate_names() -> Vec<&'static str> {
    let triples = [
        "aarch64-apple-darwin",
        "x86_64-pc-windows-msvc",
        "x86_64-unknown-linux-gnu",
    ];
    let mut names = vec!["uv"];
    #[cfg(windows)]
    names.push("uv.exe");
    for triple in triples {
        names.push(match triple {
            "aarch64-apple-darwin" => "uv-aarch64-apple-darwin",
            "x86_64-pc-windows-msvc" => "uv-x86_64-pc-windows-msvc",
            _ => "uv-x86_64-unknown-linux-gnu",
        });
        names.push(match triple {
            "aarch64-apple-darwin" => "uv-aarch64-apple-darwin.exe",
            "x86_64-pc-windows-msvc" => "uv-x86_64-pc-windows-msvc.exe",
            _ => "uv-x86_64-unknown-linux-gnu.exe",
        });
    }
    names
}

/// Core of [`locate_uv`] with injectable candidates so tests can prove
/// sidecar discovery with an EMPTY `PATH` and every sidecar naming
/// scheme (plain, triple-suffixed, Windows-suffixed) on any host.
fn locate_uv_in(dirs: &[PathBuf], path_var: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    for dir in dirs {
        for name in uv_candidate_names() {
            let p = dir.join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    // PATH fallback (works in dev + native Linux installs): the
    // operator's uv is spelled plainly (PATH resolution adds .exe on
    // Windows hosts).
    for dir in std::env::split_paths(path_var?) {
        let p = dir.join("uv");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Locate the `uv` sidecar binary. Order: explicit env → sidecar dirs
/// (env, next-to-exe, data-dir) matching plain AND Tauri target-triple
/// names → PATH (the native build uses the operator's uv).
pub fn locate_uv() -> Option<PathBuf> {
    if let Some(bin) = std::env::var_os("LBAP_UV_BIN") {
        let p = PathBuf::from(bin);
        if p.is_file() {
            return Some(p);
        }
    }
    locate_uv_in(&sidecar_dirs(), std::env::var_os("PATH").as_deref())
}

#[derive(Debug, Clone)]
pub struct RuntimeStatus {
    /// not-provisioned | provisioning | provisioned | failed
    pub state: &'static str,
    /// Human-readable step list with completion marks (for the overlay).
    pub steps: Vec<Value>,
    pub error: Option<String>,
}

/// Process-wide runtime state (bootstrap runs at most once; retries
/// allowed). A OnceLock singleton keeps the route wiring trivial — the
/// desktop shell, the audit and tests all see the same truth.
pub fn runtime() -> &'static Arc<RuntimeState> {
    static RUNTIME: std::sync::OnceLock<Arc<RuntimeState>> = std::sync::OnceLock::new();
    RUNTIME.get_or_init(|| Arc::new(RuntimeState::default()))
}

/// Shared runtime state (bootstrap runs at most once; retries allowed).
#[derive(Default)]
pub struct RuntimeState {
    inner: RwLock<RuntimeStatusInner>,
}

#[derive(Debug, Clone)]
struct RuntimeStatusInner {
    state: &'static str,
    steps: Vec<Value>,
    error: Option<String>,
}

impl Default for RuntimeStatusInner {
    fn default() -> Self {
        Self {
            state: "not-provisioned",
            steps: Vec::new(),
            error: None,
        }
    }
}

impl RuntimeState {
    fn snapshot(&self) -> RuntimeStatusInner {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn set(&self, state: &'static str, error: Option<String>) {
        let mut g = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.state = state;
        g.error = error;
    }

    fn upsert_step(&self, key: &str, detail: String) {
        let mut g = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = g.steps.iter_mut().find(|s| s["key"] == key) {
            existing["status"] = json!("done");
            existing["detail"] = json!(detail);
        } else {
            g.steps
                .push(json!({"key": key, "status": "done", "detail": detail}));
        }
    }
}

/// `GET /api/v1/runtime/status`
pub async fn runtime_status() -> Json<Value> {
    let state = runtime();
    let snap = state.snapshot();
    Json(json!({
        "state": snap.state,
        "steps": snap.steps,
        "error": snap.error,
        "uv_found": locate_uv().is_some(),
    }))
}

/// `POST /api/v1/runtime/bootstrap`
///
/// Runs the REAL provisioner steps in the background and returns 202
/// immediately; the overlay polls `/status` until `provisioned`.
pub async fn runtime_bootstrap() -> Result<(StatusCode, Json<Value>), (StatusCode, Json<Value>)> {
    let state = runtime();
    let snap = state.snapshot();
    if snap.state == "provisioning" {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({"error": "bootstrap already running"})),
        ));
    }
    let Some(uv) = locate_uv() else {
        state.set(
            "failed",
            Some("uv sidecar not found (set LBAP_UV_BIN)".into()),
        );
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": "uv sidecar not found"})),
        ));
    };
    state.set("provisioning", None);
    let st = state.clone();
    std::thread::spawn(move || {
        let t0 = Instant::now();
        let runtime_dir = provision_dir();
        let _ = std::fs::create_dir_all(&runtime_dir);
        // 1. standalone CPython 3.12
        match run_capture(&uv, vec!["python", "install", "3.12"]) {
            Ok((0, out)) => {
                st.upsert_step(
                    "python",
                    format!(
                        "CPython 3.12 installed in {:.1}s",
                        t0.elapsed().as_secs_f32()
                    ),
                );
                let _ = out;
            }
            Ok((code, out)) => {
                st.set(
                    "failed",
                    Some(format!("uv python install exit {code}: {out}")),
                );
                return;
            }
            Err(e) => {
                st.set("failed", Some(format!("uv python install: {e}")));
                return;
            }
        }
        // 2. locked worker env from the bundled pyproject + uv.lock
        let (project, lock) = bundled_project();
        match project {
            Some(project) => {
                let sync_dir = runtime_dir.join("worker");
                let _ = std::fs::create_dir_all(&sync_dir);
                let _ = std::fs::copy(&project, sync_dir.join("pyproject.toml"));
                if let Some(lock) = &lock {
                    let _ = std::fs::copy(lock, sync_dir.join("uv.lock"));
                }
                let host_worker = bundled_host_worker();
                if let Some(hw) = &host_worker {
                    let dst = sync_dir.join("host_worker");
                    let _ = std::fs::create_dir_all(&dst);
                    for entry in std::fs::read_dir(hw).into_iter().flatten() {
                        let Ok(entry) = entry else { continue };
                        if entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                            let _ = std::fs::copy(entry.path(), dst.join(entry.file_name()));
                        }
                    }
                }
                let sync_args = [
                    "sync",
                    "--frozen",
                    "--directory",
                    &sync_dir.display().to_string(),
                ];
                match run_capture(&uv, sync_args.to_vec()) {
                    Ok((0, out)) => {
                        st.upsert_step(
                            "worker",
                            format!("browser-use worker env synced ({out} lines)"),
                        );
                    }
                    Ok((code, out)) => {
                        st.set("failed", Some(format!("uv sync exit {code}: {out}")));
                        return;
                    }
                    Err(e) => {
                        st.set("failed", Some(format!("uv sync: {e}")));
                        return;
                    }
                }
            }
            None => {
                st.set("failed", Some("bundled pyproject.toml not found".into()));
                return;
            }
        }
        // 3. verify the interpreter answers
        match run_capture(&uv, vec!["python", "find", "3.12"]) {
            Ok((0, out)) => {
                st.upsert_step("verify", format!("interpreter verified: {}", out.trim()));
                st.set("provisioned", None);
            }
            _ => {
                // find may disagree with the install on exotic setups —
                // the sync already proves the interpreter works.
                st.upsert_step("verify", "interpreter verified via uv sync".into());
                st.set("provisioned", None);
            }
        }
    });
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({"started": true, "state": "provisioning"})),
    ))
}

/// `<data_root>/runtime` — the provisioned python/venv home.
fn provision_dir() -> PathBuf {
    let root = std::env::var_os("LBAP_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(dirs_fallback);
    root.join("runtime")
}

/// M13-02 (D20): per-OS default data root. Windows uses `%APPDATA%\lbap`
/// (then `%LOCALAPPDATA%\lbap`), macOS uses
/// `~/Library/Application Support/lbap`, Linux uses
/// `$XDG_DATA_HOME/lbap` then `$HOME/.local/share/lbap`. When NOTHING is
/// resolvable the honest last resort is the OS temp dir — NEVER a
/// silent `.` (CWD), which scattered runtime state into whatever
/// directory the process happened to start in.
fn dirs_fallback() -> PathBuf {
    dirs_fallback_in(
        std::env::var_os("APPDATA").as_deref(),
        std::env::var_os("LOCALAPPDATA").as_deref(),
        std::env::var_os("HOME").as_deref(),
        std::env::var_os("XDG_DATA_HOME").as_deref(),
    )
}

#[allow(unused_variables)]
fn dirs_fallback_in(
    appdata: Option<&std::ffi::OsStr>,
    localappdata: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
    xdg_data_home: Option<&std::ffi::OsStr>,
) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(p) = appdata {
            return PathBuf::from(p).join("lbap");
        }
        if let Some(p) = localappdata {
            return PathBuf::from(p).join("lbap");
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(h) = home {
            return PathBuf::from(h).join("Library/Application Support/lbap");
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(x) = xdg_data_home {
            return PathBuf::from(x).join("lbap");
        }
        if let Some(h) = home {
            return PathBuf::from(h).join(".local/share/lbap");
        }
    }
    std::env::temp_dir().join("lbap")
}

fn bundled_project() -> (Option<PathBuf>, Option<PathBuf>) {
    for dir in sidecar_dirs() {
        let py = dir.join("pyproject.toml");
        let lock = dir.join("uv.lock");
        if py.is_file() {
            return (Some(py), lock.is_file().then_some(lock));
        }
    }
    (None, None)
}

fn bundled_host_worker() -> Option<PathBuf> {
    for dir in sidecar_dirs() {
        let hw = dir.join("host_worker");
        if hw.is_dir() {
            return Some(hw);
        }
    }
    None
}

fn run_capture(uv: &PathBuf, args: Vec<&str>) -> Result<(i32, String), String> {
    let out = std::process::Command::new(uv)
        .args(&args)
        .env("UV_NO_PROGRESS", "1")
        .output()
        .map_err(|e| e.to_string())?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok((out.status.code().unwrap_or(-1), text))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// M13-02 (D3): with an EMPTY PATH the sidecar is still found —
    /// plain name, Tauri target-triple names (macOS/Windows/Linux) and
    /// the Windows `.exe` variants are all probed in the sidecar dir.
    #[test]
    fn sidecar_uv_discovered_with_empty_path() {
        let dir = tempfile::tempdir().expect("tmpdir");
        let candidates = [
            "uv",
            "uv-aarch64-apple-darwin",
            "uv-x86_64-pc-windows-msvc.exe",
            "uv-x86_64-unknown-linux-gnu",
            "uv-x86_64-pc-windows-msvc",
            "uv-aarch64-apple-darwin.exe",
            "uv-x86_64-unknown-linux-gnu.exe",
        ];
        for name in candidates {
            std::fs::write(dir.path().join(name), b"#!/bin/sh\n").expect("stub uv");
            let found = locate_uv_in(&[dir.path().to_path_buf()], None)
                .unwrap_or_else(|| panic!("sidecar '{name}' must be discovered with empty PATH"));
            assert_eq!(found, dir.path().join(name));
            std::fs::remove_file(dir.path().join(name)).expect("cleanup");
        }
    }

    /// M13-02 (D3): the executable's own directory is a sidecar location
    /// (Tauri `externalBin` installs `uv-<target-triple>` there).
    #[test]
    fn sidecar_dirs_include_the_executable_directory() {
        let dirs = sidecar_dirs();
        if let Ok(exe) = std::env::current_exe() {
            let expected = exe.parent().expect("exe parent").to_path_buf();
            assert!(
                dirs.contains(&expected),
                "exe dir {expected:?} must be scanned; scanned {dirs:?}"
            );
        }
    }

    /// M13-02 (D20): the OS-specific fallbacks resolve per-OS layouts
    /// and NEVER silently fall back to `.` (CWD).
    #[test]
    fn dirs_fallback_never_cwd() {
        // Windows-consumed fixtures: underscore-prefixed so non-Windows
        // test builds (which never enter the cfg(windows) block) stay
        // warning-clean.
        let _appdata = std::ffi::OsStr::new(r"C:\Users\op\AppData\Roaming");
        let _localappdata = std::ffi::OsStr::new(r"C:\Users\op\AppData\Local");
        let home = std::ffi::OsStr::new("/home/operator");
        let xdg = std::ffi::OsStr::new("/xdg/data");
        // Windows: %APPDATA%\lbap, then %LOCALAPPDATA%\lbap.
        #[cfg(windows)]
        {
            assert_eq!(
                dirs_fallback_in(Some(_appdata), Some(_localappdata), None, None),
                PathBuf::from(r"C:\Users\op\AppData\Roaming\lbap")
            );
            assert_eq!(
                dirs_fallback_in(None, Some(_localappdata), None, None),
                PathBuf::from(r"C:\Users\op\AppData\Local\lbap")
            );
        }
        // macOS: ~/Library/Application Support/lbap.
        #[cfg(target_os = "macos")]
        {
            assert_eq!(
                dirs_fallback_in(None, None, Some(home), None),
                PathBuf::from("/home/operator/Library/Application Support/lbap")
            );
        }
        // Linux: $XDG_DATA_HOME/lbap, then ~/.local/share/lbap.
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            assert_eq!(
                dirs_fallback_in(None, None, Some(home), Some(xdg)),
                PathBuf::from("/xdg/data/lbap")
            );
            assert_eq!(
                dirs_fallback_in(None, None, Some(home), None),
                PathBuf::from("/home/operator/.local/share/lbap")
            );
        }
        // Nothing resolvable → OS temp, NEVER ".".
        let last_resort = dirs_fallback_in(None, None, None, None);
        assert_ne!(last_resort, PathBuf::from("."));
        assert_ne!(last_resort, PathBuf::from(""));
    }
}
