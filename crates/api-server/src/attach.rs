//! Production Live Viewer attach wiring (M1-11, ADR-021): connect the
//! CDP gateway to a launched Chromium, activate the screencast
//! multiplexer, and pump its viewer fan-out into `ViewerState.frames`
//! — the seam viewer.rs marked "M1-11 e2e proves it". Input dispatch
//! flows back through a `GatewayCdpSink` bound to a Controller-scoped
//! token (the lease still gates every dispatch, M1-09).

use std::sync::Arc;

use browser_runtime::cdp::capability::Scope;
use browser_runtime::cdp::gateway::{CdpError, CdpGateway};
use browser_runtime::cdp::multiplexer::{
    MultiplexerError, ScreencastConfig, ScreencastMultiplexer,
};
use browser_runtime::control_lease::ControlLease;
use browser_runtime::input_dispatch::{InputDispatcher, Viewport};
use core_domain::LbapId;

use crate::viewer::{GatewayCdpSink, ViewerState};

/// An attached browser session: owns the gateway + multiplexer and the
/// pump task that forwards screencast frames to the viewer fan-out.
pub struct AttachedSession {
    pub gateway: Arc<CdpGateway>,
    multiplexer: ScreencastMultiplexer,
    /// Controller-scoped token secret backing `ViewerState.cdp`.
    pub controller_secret: String,
    pump: tokio::task::JoinHandle<()>,
}

/// Attach failures: gateway I/O vs multiplexer state.
#[derive(Debug, thiserror::Error)]
pub enum AttachError {
    #[error(transparent)]
    Cdp(#[from] CdpError),
    #[error(transparent)]
    Multiplexer(#[from] MultiplexerError),
}

/// Attach a launched Chromium (browser-wide DevTools WS URL from
/// DevToolsActivePort) to a viewer state. Returns the session handle.
pub async fn attach(
    state: &Arc<ViewerState>,
    page_ws_url: &str,
    config: ScreencastConfig,
) -> Result<AttachedSession, AttachError> {
    // PAGE-level socket (chromium::discover_page_ws_url): CfT 140+
    // headless refuses page-domain sessionId routing on the
    // browser-wide socket — the M1-11 gate caught this; see ADR-021.
    let gateway = CdpGateway::connect_page(page_ws_url).await?;
    // Input dispatch: Controller scope — the dispatcher enforces the
    // human-held lease before anything reaches CDP.
    let controller = gateway.issue_token(Scope::Controller);
    let controller_secret = controller.secret().to_string();
    let sink = Arc::new(GatewayCdpSink(
        gateway.scoped_sender_for_secret(&controller_secret)?,
    ));
    // Swap the honest not-attached placeholder for the real sink.
    *state.cdp.write().await = sink as Arc<dyn crate::viewer::CdpSink>;

    let mut multiplexer = ScreencastMultiplexer::new(gateway.system_sender());
    // Subscribe BEFORE activating so no first frame is lost to the race.
    let mut pump_rx = multiplexer.subscribe_viewer();
    multiplexer.activate(config).await?;

    let frames_tx = state.frames.clone();
    let pump = tokio::spawn(async move {
        loop {
            match pump_rx.recv().await {
                Ok(frame) => {
                    #[cfg(feature = "attach_debug")]
                    eprintln!(
                        "[attach] frame seq={} bytes={} viewers={}",
                        frame.seq,
                        frame.data_base64.len(),
                        frames_tx.receiver_count()
                    );
                    let _ = frames_tx.send(frame);
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    // A slow ViewerState consumer must NOT kill the pump:
                    // skip the dropped frames and keep the stream alive.
                    #[cfg(feature = "attach_debug")]
                    eprintln!("[attach] pump lagged, {n} frames dropped");
                    #[cfg(not(feature = "attach_debug"))]
                    let _ = n;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    #[cfg(feature = "attach_debug")]
                    eprintln!("[attach] multiplexer viewer stream ended");
                    return;
                }
            }
        }
    });

    Ok(AttachedSession {
        gateway,
        multiplexer,
        controller_secret,
        pump,
    })
}

impl AttachedSession {
    /// M7-03 (ADR-059): the recorder fan-out — the wall-clock-paced MP4
    /// recorder consumes THIS stream (never the viewer's).
    #[must_use]
    pub fn subscribe_recorder(
        &self,
    ) -> tokio::sync::broadcast::Receiver<browser_runtime::cdp::multiplexer::MultiplexedFrame> {
        self.multiplexer.subscribe_recorder()
    }

    /// Graceful detach: stop the screencast, stop the pump. The gateway
    /// (and its socket tasks) closes when the last Arc drops. A browser
    /// that is ALREADY gone (socket closed by supervisor stop) counts as
    /// detached — the screencast cannot outlive it.
    pub async fn detach(mut self) -> Result<(), MultiplexerError> {
        match self.multiplexer.deactivate().await {
            Ok(()) => {}
            Err(MultiplexerError::Gateway(CdpError::ConnectionClosed)) => {}
            Err(err) => return Err(err),
        }
        self.pump.abort();
        Ok(())
    }
}

/// Build a viewer state whose input sink is not yet attached (any
/// dispatch fails honestly until `attach` swaps in the gateway sink).
pub fn detached_viewer_state(viewport: Viewport) -> Arc<ViewerState> {
    let lease = ControlLease::new(LbapId::generate());
    let (frames, _) = tokio::sync::broadcast::channel(64);
    Arc::new(ViewerState {
        lease: Arc::new(tokio::sync::Mutex::new(lease)),
        dispatcher: InputDispatcher::new(viewport),
        frames: frames.clone(),
        cdp: Arc::new(tokio::sync::RwLock::new(
            Arc::new(NotAttachedSink) as Arc<dyn crate::viewer::CdpSink>
        )),
        source_session: Arc::new(tokio::sync::RwLock::new(None)),
    })
}

/// Honest placeholder: input dispatch before an attach is an error, not
/// a silent drop.
struct NotAttachedSink;

impl crate::viewer::CdpSink for NotAttachedSink {
    fn send<'a>(
        &'a self,
        method: &'a str,
        _params: Option<serde_json::Value>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), CdpError>> + Send + 'a>>
    {
        Box::pin(async move {
            Err(CdpError::Parse(format!(
                "no browser attached; cannot dispatch {method}"
            )))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use browser_runtime::input_dispatch::HumanInput;

    #[tokio::test]
    async fn detached_state_dispatch_is_an_honest_error() {
        let state = detached_viewer_state(Viewport {
            width: 1280,
            height: 720,
        });
        let err = state
            .cdp
            .read()
            .await
            .send("Input.dispatchMouseEvent", Some(serde_json::json!({})))
            .await;
        assert!(
            err.is_err(),
            "pre-attach dispatch must fail, not silently drop"
        );
        let message = err.unwrap_err().to_string();
        assert!(message.contains("no browser attached"), "{message}");
        // And the dispatcher gate still works on the detached state.
        let input = HumanInput::Mouse {
            event_type: "mousePressed".to_string(),
            x: 10,
            y: 10,
            button: Some("left".to_string()),
            click_count: Some(1),
        };
        let lease = state.lease.lock().await;
        let gated = state.dispatcher.gate(&lease, &input);
        assert!(gated.is_err(), "unheld lease: mouse input must be gated");
        // InsertText is the read-only exception (clipboard/IME bridge).
        let insert = HumanInput::InsertText {
            text: "hi".to_string(),
        };
        assert!(
            state.dispatcher.gate(&lease, &insert).is_ok(),
            "InsertText is allowed even on a read-only viewer"
        );
    }
}
