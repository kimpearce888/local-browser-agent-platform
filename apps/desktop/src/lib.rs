//! LBAP desktop shell (M12-02): Tauri v2 wrapping the REAL control
//! plane in-process.
//!
//! - `api_server::spawn_serve_with` runs the full control plane on
//!   `127.0.0.1:8674` (ephemeral fallback when the default port is
//!   taken), with the durable data root under the OS app-data dir.
//! - The window loads the bound URL — the server serves the SAME
//!   React Studio build the web deployment uses (`frontendDist` keeps
//!   `../../ui/dist` bundled as fallback assets).
//! - System tray: Open (show+focus the window) and Quit.
//! - M13-02 (D3): the bundled uv sidecar (Tauri `externalBin` installs
//!   it next to the executable) and the bundled worker resources (the
//!   Tauri resource dir) are exported to the control plane BEFORE boot
//!   via `LBAP_SIDECAR_DIR` / `LBAP_UV_BIN` / `LBAP_DATA_DIR`, so the
//!   first-run provisioner finds what we ship.
//! - M13-02 (D22): Quit keeps a `ControlPlaneHandle` and REAPS the
//!   child process trees (Chromium + Python workers) explicitly before
//!   `app.exit(0)` — no orphans, on any OS.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Mutex;

// `path`/`get_webview_window`/`app_handle`/`default_window_icon` all come
// from the `Manager` trait — it must be in scope at every call site.
use tauri::Manager;

/// The default control-plane port (PSD §3.4 loopback-first).
pub const DEFAULT_PORT: u16 = 8_674;

/// The live control-plane handle, installed during setup so the tray's
/// Quit (and window close) can tear the child trees down explicitly.
static CONTROL_PLANE: Mutex<Option<api_server::ControlPlaneHandle>> = Mutex::new(None);

/// Resolve the durable data root: `$LBAP_DATA_DIR` wins (power users +
/// tests), else `<app_data_dir>/data` (created on demand).
fn data_root(app_data: &std::path::Path) -> PathBuf {
    if let Some(dir) = std::env::var_os("LBAP_DATA_DIR") {
        return PathBuf::from(dir);
    }
    app_data.join("data")
}

/// M13-02 (D3): point the control plane at the BUNDLED sidecar before
/// boot. Tauri v2 layout per OS:
///   - macOS .app:   exe in `Contents/MacOS/`, resources in `Contents/Resources/`
///   - Linux AppImage: mounted exe + resources under the squashfs root
///   - Windows NSIS:  exe + resources in the install dir
/// `resource_dir()` is where the bundled `pyproject.toml`/`uv.lock`/
/// `host_worker/*` land; the uv sidecar sits next to the executable
/// (`uv-<target-triple>`), which `runtime::locate_uv` now also scans.
fn export_sidecar_env(resource_dir: &std::path::Path) {
    // Resources: pyproject.toml/uv.lock/host_worker/* land here, and
    // runtime.rs copies them into <data>/runtime/worker for
    // `uv sync --frozen`.
    if std::env::var_os("LBAP_SIDECAR_DIR").is_none() {
        std::env::set_var("LBAP_SIDECAR_DIR", resource_dir);
    }
    // The uv sidecar itself: Tauri `externalBin` renames it
    // `uv-<target-triple>[.exe]` next to the exe. Point LBAP_UV_BIN at
    // it when it exists so locate_uv() never has to guess.
    if std::env::var_os("LBAP_UV_BIN").is_none() {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(parent) = exe.parent() {
                if let Some(uv) = find_bundled_uv(parent) {
                    std::env::set_var("LBAP_UV_BIN", &uv);
                }
            }
        }
    }
}

/// The Tauri-side twin of `runtime::uv_candidate_names`: any bundled
/// `uv`/`uv-<target-triple>[.exe]` next to the executable.
fn find_bundled_uv(exe_dir: &std::path::Path) -> Option<PathBuf> {
    for name in [
        "uv",
        "uv.exe",
        "uv-aarch64-apple-darwin",
        "uv-aarch64-apple-darwin.exe",
        "uv-x86_64-pc-windows-msvc",
        "uv-x86_64-pc-windows-msvc.exe",
        "uv-x86_64-unknown-linux-gnu",
        "uv-x86_64-unknown-linux-gnu.exe",
    ] {
        let p = exe_dir.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Spawn the control plane in-process. Returns the bound address AND
/// the teardown handle (D22).
///
/// `8674` is the product default; a busy port (another LBAP instance,
/// a dev server) falls back to an OS-assigned ephemeral port so the
/// desktop shell NEVER fails to start because of a port collision.
async fn spawn_control_plane(
    data_root: PathBuf,
) -> Result<(SocketAddr, api_server::ControlPlaneHandle), String> {
    match api_server::spawn_serve_with_handle(
        SocketAddr::from(([127, 0, 0, 1], DEFAULT_PORT)),
        data_root.clone(),
    )
    .await
    {
        Ok(pair) => Ok(pair),
        Err(first) => api_server::spawn_serve_with_handle(SocketAddr::from(([127, 0, 0, 1], 0)), data_root)
            .await
            .map_err(|second| {
                format!("control plane bind failed (8674: {first}, ephemeral: {second})")
            }),
    }
}

/// M13-02 (D22): explicit child-tree teardown, then exit. Chromium and
/// Python worker processes are reaped via the control-plane handle
/// (supervisor kill_process_group / Windows `taskkill /F /T`); the OS
/// reaps whatever racing children remain once the process exits.
fn quit_cleanly(handle: tauri::AppHandle) {
    let teardown = CONTROL_PLANE
        .lock()
        .ok()
        .and_then(|slot| slot.clone());
    tauri::async_runtime::spawn(async move {
        if let Some(cp) = teardown {
            let stopped = cp.shutdown().await;
            if stopped > 0 {
                eprintln!("lbap desktop: reaped {stopped} live browser tree(s) on quit");
            }
        }
        handle.exit(0);
    });
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let data_root = data_root(&app.path().app_data_dir()?);
            // M13-02 (D3): export the bundled sidecar locations BEFORE
            // the control plane boots (its provisioner reads them).
            if let Ok(resource) = app.path().resource_dir() {
                export_sidecar_env(&resource);
            }
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                match spawn_control_plane(data_root).await {
                    Ok((bound, cp)) => {
                        if let Ok(mut slot) = CONTROL_PLANE.lock() {
                            *slot = Some(cp);
                        }
                        // Point the main window at the REAL server (it
                        // serves the React Studio from ui-dist).
                        if let Some(window) = handle.get_webview_window("main") {
                            let url = format!("http://{bound}/");
                            if window.navigate(url.parse().unwrap()).is_err() {
                                let _ = window.eval(&format!("location.assign({url:?})"));
                            }
                        }
                    }
                    Err(e) => {
                        eprintln!("{e}");
                    }
                }
            });
            build_tray(app.handle().clone())?;
            Ok(())
        })
        .on_window_event(|window, event| {
            // The shell closes like a desktop app: closing the window
            // quits cleanly (child trees reaped first, D22).
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                quit_cleanly(window.app_handle().clone());
                api.prevent_close();
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running LBAP desktop shell");
}

/// System tray: Open (show + focus) and Quit (clean teardown via D22).
fn build_tray(handle: tauri::AppHandle) -> Result<(), tauri::Error> {
    use tauri::{
        menu::{Menu, MenuItem},
        tray::TrayIconBuilder,
    };
    let open = MenuItem::with_id(&handle, "open", "Open LBAP", true, None::<&str>)?;
    let quit = MenuItem::with_id(&handle, "quit", "Quit LBAP", true, None::<&str>)?;
    let menu = Menu::with_items(&handle, &[&open, &quit])?;
    let _tray = TrayIconBuilder::with_id("lbap-tray")
        .icon(
            handle
                .default_window_icon()
                .cloned()
                .unwrap_or_else(|| tauri::image::Image::new(&[0u8; 4], 1, 1)),
        )
        .tooltip("Local Browser Agent Platform")
        .menu(&menu)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.show();
                    let _ = window.set_focus();
                }
            }
            "quit" => quit_cleanly(app.clone()),
            _ => {}
        })
        .build(&handle)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// M13-02 (D3): the bundled-uv search finds every Tauri sidecar
    /// naming scheme next to the (real) executable directory.
    #[test]
    fn find_bundled_uv_matches_all_sidecar_names() {
        let dir = tempfile::tempdir().expect("tmpdir");
        for name in [
            "uv",
            "uv.exe",
            "uv-aarch64-apple-darwin",
            "uv-x86_64-pc-windows-msvc.exe",
            "uv-x86_64-unknown-linux-gnu",
        ] {
            std::fs::write(dir.path().join(name), b"stub").expect("stub uv");
            assert_eq!(
                find_bundled_uv(dir.path()),
                Some(dir.path().join(name)),
                "sidecar '{name}' must be discoverable"
            );
            std::fs::remove_file(dir.path().join(name)).expect("cleanup");
        }
        assert_eq!(find_bundled_uv(dir.path()), None, "nothing bundled");
    }
}
