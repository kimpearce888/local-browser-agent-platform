//! Minimal gateway probe: does CdpGateway::connect_page deliver
//! Page.screencastFrame events from the pinned CfT? Opt-in:
//! LBAP_M1_GATE=1 + M1_CFT_ZIP or chromium on PATH.

use std::sync::Arc;

use browser_runtime::cdp::capability::Scope;
use browser_runtime::cdp::gateway::CdpGateway;
use browser_runtime::chromium::{self, ChromiumInstaller};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gateway_page_socket_receives_screencast_events() {
    if std::env::var("LBAP_M1_GATE").as_deref() != Ok("1") {
        eprintln!("SKIP: set LBAP_M1_GATE=1");
        return;
    }
    let root = tempfile::tempdir().expect("root");
    let executable: Arc<std::path::PathBuf> = Arc::new(
        tokio::task::spawn_blocking({
            let root = root.path().to_path_buf();
            move || {
                if let Ok(p) = std::env::var("LBAP_CHROMIUM_PATH") {
                    return std::path::PathBuf::from(p);
                }
                if let Ok(p) = chromium::detect_system_executable() {
                    return p;
                }
                let fetch = |url: &str| -> Result<Vec<u8>, chromium::BrowserError> {
                    if let Ok(zip) = std::env::var("M1_CFT_ZIP") {
                        let path = std::path::PathBuf::from(zip);
                        if path.exists() {
                            return std::fs::read(&path).map_err(|e| chromium::BrowserError::Io {
                                path: path.display().to_string(),
                                source: e,
                            });
                        }
                    }
                    chromium::http_fetch(url)
                };
                let installer = ChromiumInstaller::new(root, fetch);
                installer.ensure_installed().expect("install")
            }
        })
        .await
        .expect("join"),
    );
    let sup = std::sync::Arc::new(browser_runtime::supervisor::ChromiumSupervisor::new(
        root.path().join("browsers"),
    ));
    let session = core_domain::LbapId::generate();
    let lease = std::sync::Arc::new(std::sync::Mutex::new(core_domain::ProfileLease::new(
        core_domain::LbapId::generate(),
    )));
    lease
        .lock()
        .expect("lock")
        .acquire(session)
        .expect("acquire");
    let opts = browser_runtime::supervisor::LaunchOptions {
        headless: true,
        extra_args: vec!["--no-sandbox".into(), "--window-size=1280,720".into()],
        ..Default::default()
    };
    std::fs::create_dir_all(root.path().join("browsers")).expect("browsers root");
    let (mut handle, page_ws) = {
        let sup = std::sync::Arc::clone(&sup);
        let executable = Arc::clone(&executable);
        let lease = std::sync::Arc::clone(&lease);
        let opts = opts.clone();
        tokio::task::spawn_blocking(move || {
            let handle = {
                let lease_guard = lease.lock().expect("lock");
                sup.launch(&lease_guard, session, &executable, &opts)
                    .expect("launch")
            };
            let page_ws =
                chromium::discover_page_ws_url(handle.cdp_port.expect("port")).expect("page ws");
            (handle, page_ws)
        })
        .await
        .expect("join")
    };
    eprintln!("page ws: {page_ws}");

    let gateway = CdpGateway::connect_page(&page_ws).await.expect("connect");
    let token = gateway.issue_token(Scope::System);
    let sender = gateway
        .scoped_sender_for_secret(token.secret())
        .expect("scope");
    let mut events = sender.subscribe_events();
    // Screencast must bind BEFORE navigating: CfT replaces the target on
    // cross-process navigation, and a later startScreencast on the old
    // socket hits "Not attached to an active page" (-32000).
    let reply = sender
        .send(
            "Page.startScreencast",
            Some(serde_json::json!({"format": "jpeg", "quality": 50})),
        )
        .await
        .expect("startScreencast send");
    eprintln!(
        "startScreencast reply: error={:?} result={:?}",
        reply.error, reply.result
    );
    let nav = sender
        .send(
            "Page.navigate",
            Some(serde_json::json!({"url": "data:text/html,<h1>probe</h1>"})),
        )
        .await
        .expect("navigate send");
    eprintln!(
        "navigate reply: error={:?} result={:?}",
        nav.error, nav.result
    );

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(12);
    let mut frames = 0;
    let mut other = 0;
    while tokio::time::Instant::now() < deadline && frames < 2 {
        match tokio::time::timeout_at(deadline, events.recv()).await {
            Ok(Ok(event)) => {
                if event.method == "Page.screencastFrame" {
                    frames += 1;
                    eprintln!("FRAME {frames}");
                } else {
                    other += 1;
                    eprintln!("event: {}", event.method);
                }
            }
            _ => break,
        }
    }
    tokio::task::spawn_blocking(move || {
        let mut lease_guard = lease.lock().expect("lock");
        sup.stop(&mut handle, &mut lease_guard, session, &opts)
            .expect("stop")
    })
    .await
    .expect("join stop");
    eprintln!("RESULT: frames={frames} other={other}");
    assert!(
        frames >= 1,
        "expected screencast frames, got {frames} (other={other})"
    );
}
