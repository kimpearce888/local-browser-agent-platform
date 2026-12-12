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
//! - Teardown: the server task lives inside the tauri async runtime —
//!   process exit reaps it and the OS reaps the child trees via the
//!   supervisor's kill-on-drop handles.

use std::net::SocketAddr;
use std::path::PathBuf;

// `path`/`get_webview_window`/`app_handle`/`default_window_icon` all come
// from the `Manager` trait — it must be in scope at every call site.
use tauri::Manager;

/// The default control-plane port (PSD §3.4 loopback-first).
pub const DEFAULT_PORT: u16 = 8_674;

/// Resolve the durable data root: `$LBAP_DATA_DIR` wins (power users +
/// tests), else `<app_data_dir>/data` (created on demand).
fn data_root(app_data: &std::path::Path) -> PathBuf {
    if let Some(dir) = std::env::var_os("LBAP_DATA_DIR") {
        return PathBuf::from(dir);
    }
    app_data.join("data")
}

/// Spawn the control plane in-process. Returns the bound address.
///
/// `8674` is the product default; a busy port (another LBAP instance,
/// a dev server) falls back to an OS-assigned ephemeral port so the
/// desktop shell NEVER fails to start because of a port collision.
async fn spawn_control_plane(data_root: PathBuf) -> Result<SocketAddr, String> {
    match api_server::spawn_serve_with(
        SocketAddr::from(([127, 0, 0, 1], DEFAULT_PORT)),
        data_root.clone(),
        false,
    )
    .await
    {
        Ok(bound) => Ok(bound),
        Err(first) => {
            api_server::spawn_serve_with(SocketAddr::from(([127, 0, 0, 1], 0)), data_root, false)
                .await
                .map_err(|second| {
                    format!("control plane bind failed (8674: {first}, ephemeral: {second})")
                })
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let data_root = data_root(&app.path().app_data_dir()?);
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                match spawn_control_plane(data_root).await {
                    Ok(bound) => {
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
            // exits the app (and with it, the in-process control plane).
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                window.app_handle().exit(0);
                api.prevent_close();
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running LBAP desktop shell");
}

/// System tray: Open (show + focus) and Quit (clean teardown via exit).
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
            "quit" => app.exit(0),
            _ => {}
        })
        .build(&handle)?;
    Ok(())
}
