//! Live Viewer WebSocket bridge (PSD §3.3, M1-09, ADR-019): fans the
//! single multiplexer screencast stream out to the Web UI and forwards
//! scoped human input into the CDP gateway.
//!
//! Layering: this bridge is a PLATFORM component speaking to the gateway
//! through a `System`-scope sender (in-process, never over the wire), but
//! it ENFORCES the per-consumer capability policy itself: every input is
//! gated by the `ControlLease` (human-held for dispatch, read-only
//! otherwise) and re-checked against `capability::allows` for the
//! effective scope (`Controller` while the human drives, `Viewer` for
//! the clipboard/IME bridge). Enforcement is double: policy here,
//! capability in the gateway.

use std::sync::Arc;

use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::response::IntoResponse;
use serde_json::{json, Value};
use tokio::sync::{broadcast, Mutex};

use browser_runtime::cdp::capability::{self, Scope};
use browser_runtime::cdp::gateway::{CdpError, ScopedSender};
use browser_runtime::cdp::multiplexer::MultiplexedFrame;
use browser_runtime::control_lease::{ControlLease, Controller};
use browser_runtime::input_dispatch::{HumanInput, InputDispatchError, InputDispatcher};

/// The CDP egress the bridge forwards gated input through. Production
/// impl wraps the gateway's `System` sender; tests record calls.
pub trait CdpSink: Send + Sync {
    fn send<'a>(
        &'a self,
        method: &'a str,
        params: Option<Value>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), CdpError>> + Send + 'a>>;

    /// Session-scoped variant: dispatch into the CDP page session that
    /// PRODUCED the screencast frames (the tab the human sees). Sinks
    /// that cannot target sessions fail honestly.
    fn send_session<'a>(
        &'a self,
        method: &'a str,
        params: Option<Value>,
        _session: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), CdpError>> + Send + 'a>>
    {
        Box::pin(async move {
            Err(CdpError::Parse(
                "sink does not support session-scoped dispatch".into(),
            ))
        })
    }
}

/// Production impl: forward through the gateway's System sender (the
/// bridge re-checks the effective scope BEFORE the send).
pub struct GatewayCdpSink(pub ScopedSender);

impl CdpSink for GatewayCdpSink {
    fn send<'a>(
        &'a self,
        method: &'a str,
        params: Option<Value>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), CdpError>> + Send + 'a>>
    {
        Box::pin(async move { self.0.send(method, params).await.map(|_| ()) })
    }

    fn send_session<'a>(
        &'a self,
        method: &'a str,
        params: Option<Value>,
        session: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), CdpError>> + Send + 'a>>
    {
        Box::pin(async move {
            self.0
                .send_session(method, params, session)
                .await
                .map(|_| ())
        })
    }
}

/// Shared Live Viewer state (one per supervisor/browser).
pub struct ViewerState {
    pub lease: Arc<Mutex<ControlLease>>,
    pub dispatcher: InputDispatcher,
    /// Fan-out of the multiplexer's viewer stream (production wiring
    /// forwards multiplexer frames into this sender; M1-11 e2e proves it).
    pub frames: broadcast::Sender<MultiplexedFrame>,
    /// Swap-in-able sink (None-attached placeholder until M1-11 attach).
    pub cdp: Arc<tokio::sync::RwLock<Arc<dyn CdpSink>>>,
    /// The CDP page session of the frames the viewer is CURRENTLY
    /// showing (updated per frame). Takeover input dispatches into it so
    /// the human steers exactly what they see — even after the agent
    /// opened extra tabs.
    pub source_session: Arc<tokio::sync::RwLock<Option<String>>>,
}

/// Build the router with the viewer WS route attached.
pub fn build_router(state: Arc<ViewerState>, meta: crate::ServerMeta) -> axum::Router {
    let viewer: axum::Router<Arc<ViewerState>> =
        axum::Router::new().route("/api/v1/viewer/{session}", axum::routing::get(viewer_ws));
    crate::build_router(meta).merge(viewer.with_state(state))
}

async fn viewer_ws(
    ws: WebSocketUpgrade,
    State(state): State<Arc<ViewerState>>,
    Path(session): Path<String>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| run_viewer(socket, state, session))
}

pub async fn run_viewer(mut socket: WebSocket, state: Arc<ViewerState>, session: String) {
    let mut frames = state.frames.subscribe();
    // Initial lease snapshot so late joiners know who controls.
    let (controller, viewport_locked) = {
        let lease = state.lease.lock().await;
        (lease.controller(), lease.viewport_locked())
    };
    if send_json(&mut socket, &lease_message(controller, viewport_locked))
        .await
        .is_err()
    {
        return;
    }

    loop {
        tokio::select! {
            frame = frames.recv() => {
                match frame {
                    Ok(frame) => {
                        if let Some(src) = &frame.source_session {
                            let mut slot = state.source_session.write().await;
                            if slot.as_deref() != Some(src.as_str()) {
                                *slot = Some(src.clone());
                            }
                        }
                        #[cfg(feature = "attach_debug")]
                        eprintln!(
                            "[viewer-ws] forward frame seq={} bytes={}",
                            frame.seq,
                            frame.data_base64.len()
                        );
                        let msg = json!({
                            "kind": "frame",
                            "frame_id": frame.frame_id,
                            "data_base64": frame.data_base64,
                            "seq": frame.seq,
                            "metadata": frame.metadata,
                        });
                        if send_json(&mut socket, &msg).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        #[cfg(feature = "attach_debug")]
                        eprintln!("[viewer-ws] lagged, {n} frames dropped");
                        // Backpressure surfaced, never hidden (gateway law).
                        let _ = send_json(
                            &mut socket,
                            &json!({ "kind": "lagged", "dropped": n }),
                        ).await;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            msg = socket.recv() => {
                // Protocol frames are NOT disconnects: a client ping (the
                // `websockets` client pings every 20s) must be answered,
                // never treated as the end of the stream (M11 audit: the
                // viewer WS died at the first ping and the takeover froze).
                let text = match msg {
                    Some(Ok(WsMessage::Text(text))) => text,
                    Some(Ok(WsMessage::Ping(payload))) => {
                        let _ = socket.send(WsMessage::Pong(payload)).await;
                        continue;
                    }
                    Some(Ok(WsMessage::Pong(_))) | Some(Ok(WsMessage::Binary(_))) => continue,
                    Some(Ok(WsMessage::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => continue,
                };
                let reply = handle_client_message(&state, &session, &text).await;
                let changed_lease = matches!(
                    reply.get("kind").and_then(Value::as_str),
                    Some("lease")
                );
                if send_json(&mut socket, &reply).await.is_err() {
                    break;
                }
                if changed_lease {
                    let lease = state.lease.lock().await;
                    let _ = send_json(
                        &mut socket,
                        &lease_message(lease.controller(), lease.viewport_locked()),
                    )
                    .await;
                }
            }
        }
    }
}

fn lease_message(controller: Option<Controller>, viewport_locked: bool) -> Value {
    json!({
        "kind": "lease",
        "controller": controller,
        "viewport_locked": viewport_locked,
    })
}

async fn send_json(socket: &mut WebSocket, msg: &Value) -> Result<(), axum::Error> {
    socket.send(WsMessage::Text(msg.to_string().into())).await
}

async fn handle_client_message(state: &ViewerState, session: &str, text: &str) -> Value {
    let msg: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => return json!({ "kind": "error", "message": format!("bad json: {e}") }),
    };
    let kind = msg.get("kind").and_then(Value::as_str).unwrap_or("");
    match kind {
        "take_control" => {
            let mut lease = state.lease.lock().await;
            match lease.acquire(Controller::Human) {
                Ok(()) => json!({ "kind": "lease", "accepted": true }),
                Err(e) => json!({ "kind": "error", "message": e.to_string() }),
            }
        }
        "release" => {
            let mut lease = state.lease.lock().await;
            match lease.release(Controller::Human) {
                Ok(()) => json!({ "kind": "lease", "released": true }),
                Err(e) => json!({ "kind": "error", "message": e.to_string() }),
            }
        }
        "input" => {
            let input = match HumanInput::from_message(&msg) {
                Ok(i) => i,
                Err(e) => return json!({ "kind": "error", "message": e.to_string() }),
            };
            dispatch_input(state, session, &input).await
        }
        other => json!({ "kind": "error", "message": format!("unknown kind {other:?}") }),
    }
}

async fn dispatch_input(state: &ViewerState, session: &str, input: &HumanInput) -> Value {
    let lease = state.lease.lock().await;
    let (method, params) = match state.dispatcher.gate(&lease, input) {
        Ok(call) => call,
        Err(e @ InputDispatchError::AgentHoldsControl) => {
            return json!({ "kind": "error", "message": e.to_string() })
        }
        Err(e) => return json!({ "kind": "error", "message": e.to_string() }),
    };
    drop(lease);
    // Second lock: the effective scope must actually allow the method.
    let effective_scope = if matches!(input, HumanInput::InsertText { .. }) {
        Scope::Viewer
    } else {
        Scope::Controller
    };
    if !capability::allows(effective_scope, &method) {
        return json!({
            "kind": "error",
            "message": format!("scope {effective_scope:?} forbids {method}"),
        });
    }
    // Dispatch into the session that produced the frames whenever we
    // know it (the displayed tab), falling back to the gateway's own
    // page-session resolution.
    let sink = state.cdp.read().await;
    let src = state.source_session.read().await.clone();
    // Durable dispatch trace: which CDP page session received each
    // takeover event (the follow-the-active-tab correctness depends on
    // this being the tab the human is looking at).
    eprintln!(
        "[viewer] dispatch {method} -> cdp session {}",
        src.as_deref().unwrap_or("<gateway-resolved>")
    );
    let result = match src {
        Some(src) => sink.send_session(&method, Some(params), &src).await,
        None => sink.send(&method, Some(params)).await,
    };
    drop(sink);
    match result {
        Ok(()) => json!({ "kind": "ack", "method": method, "session": session }),
        Err(e) => json!({ "kind": "error", "message": e.to_string() }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_domain::LbapId;
    use futures_util::{SinkExt, StreamExt};
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::Message as RawMessage;

    /// Records every CDP method the bridge forwards.
    struct RecordingSink {
        calls: std::sync::Mutex<Vec<(String, Value)>>,
    }

    impl RecordingSink {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                calls: std::sync::Mutex::new(Vec::new()),
            })
        }
    }

    impl CdpSink for RecordingSink {
        fn send<'a>(
            &'a self,
            method: &'a str,
            params: Option<Value>,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), CdpError>> + Send + 'a>>
        {
            Box::pin(async move {
                self.calls
                    .lock()
                    .expect("calls lock")
                    .push((method.to_string(), params.unwrap_or(Value::Null)));
                Ok(())
            })
        }
    }

    fn test_state() -> (
        Arc<ViewerState>,
        broadcast::Sender<MultiplexedFrame>,
        Arc<RecordingSink>,
    ) {
        let sink = RecordingSink::new();
        let lease = ControlLease::new(LbapId::generate());
        let (frames, _) = broadcast::channel(16);
        let state = Arc::new(ViewerState {
            lease: Arc::new(Mutex::new(lease)),
            dispatcher: InputDispatcher::new(browser_runtime::input_dispatch::Viewport {
                width: 1280,
                height: 720,
            }),
            frames: frames.clone(),
            cdp: Arc::new(tokio::sync::RwLock::new(sink.clone() as Arc<dyn CdpSink>)),
            source_session: Arc::new(tokio::sync::RwLock::new(None)),
        });
        (state, frames, sink)
    }

    async fn spawn_server(state: Arc<ViewerState>) -> String {
        let router = build_router(state, crate::ServerMeta::current());
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            axum::serve(listener, router).await.expect("serve");
        });
        format!("ws://{addr}/api/v1/viewer/session-1")
    }

    type WsSink = futures_util::stream::SplitSink<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        RawMessage,
    >;
    type WsStream = futures_util::stream::SplitStream<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    >;

    async fn connect(url: &str) -> (WsSink, WsStream) {
        let request = url.into_client_request().expect("request");
        let (ws, _) = tokio_tungstenite::connect_async(request)
            .await
            .expect("ws connect");
        ws.split()
    }

    /// Full-duplex reader: a dedicated task drains the WS stream into a
    /// channel so sends never wait on a shared split state (the
    /// sequential split+flush pattern deadlocks against a peer that
    /// replies while writes queue).
    async fn spawn_reader(stream: WsStream) -> tokio::sync::mpsc::Receiver<Value> {
        let (tx, rx) = tokio::sync::mpsc::channel::<Value>(64);
        tokio::spawn(async move {
            let mut stream = stream;
            while let Some(Ok(RawMessage::Text(text))) = stream.next().await {
                if let Ok(v) = serde_json::from_str::<Value>(&text) {
                    if tx.send(v).await.is_err() {
                        break;
                    }
                }
            }
        });
        rx
    }

    async fn next_json(rx: &mut tokio::sync::mpsc::Receiver<Value>) -> Value {
        tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("no timeout waiting for a viewer message")
            .expect("reader alive")
    }

    #[tokio::test]
    async fn viewer_bridge_roundtrip_input_lease_and_frames() {
        let (state, frames, sink) = test_state();
        let url = spawn_server(Arc::clone(&state)).await;
        let (mut tx, stream) = connect(&url).await;
        let mut rx = spawn_reader(stream).await;

        // 1. Initial lease snapshot arrives on connect.
        let first = next_json(&mut rx).await;
        assert_eq!(first["kind"], "lease");
        assert_eq!(first["controller"], Value::Null);

        // 2. Input while NOBODY controls → refused with the law's wording.
        tx.send(RawMessage::Text(
            json!({"kind":"input","input":{"type":"mouse","event_type":"mousePressed","x":10,"y":20}})
                .to_string()
                .into(),
        ))
        .await
        .expect("ws send must succeed on an open socket");
        let reply = next_json(&mut rx).await;
        assert_eq!(reply["kind"], "error");
        assert!(
            reply["message"]
                .as_str()
                .expect("message")
                .contains("agent"),
            "read-only refusal mentions who holds control: {reply}"
        );

        // 3. take_control → reply + announcement; lease flips to human.
        tx.send(RawMessage::Text(
            json!({"kind":"take_control"}).to_string().into(),
        ))
        .await
        .expect("ws send must succeed on an open socket");
        let reply = next_json(&mut rx).await;
        assert_eq!(reply["kind"], "lease");
        assert_eq!(reply["accepted"], true);
        let flip = next_json(&mut rx).await;
        assert_eq!(flip["kind"], "lease");
        assert_eq!(flip["controller"], "human");
        assert_eq!(flip["viewport_locked"], false);

        // 4. Mouse input now dispatches through the CDP sink.
        tx.send(RawMessage::Text(
            json!({"kind":"input","input":{"type":"mouse","event_type":"mousePressed","x":400,"y":300,"button":"left","click_count":1}})
                .to_string()
                .into(),
        ))
        .await
        .expect("ws send must succeed on an open socket");
        let ack = next_json(&mut rx).await;
        assert_eq!(ack["kind"], "ack");
        assert_eq!(ack["method"], "Input.dispatchMouseEvent");
        // The std-Mutex guard MUST be scoped: held across later server
        // dispatches it deadlocks the current_thread runtime (a real
        // hang that cost a full debug cycle — lesson recorded in ADR-019).
        {
            let calls = sink.calls.lock().expect("calls");
            let (method, params) = &calls[calls.len() - 1];
            assert_eq!(method, "Input.dispatchMouseEvent");
            assert_eq!(params["x"], 400);
            assert_eq!(params["y"], 300);
        }

        // 5. Out-of-viewport input refused.
        tx.send(RawMessage::Text(
            json!({"kind":"input","input":{"type":"mouse","event_type":"mouseMoved","x":9999,"y":0}})
                .to_string()
                .into(),
        ))
        .await
        .expect("ws send must succeed on an open socket");
        let reply = next_json(&mut rx).await;
        assert_eq!(reply["kind"], "error");
        assert!(reply["message"].as_str().expect("m").contains("viewport"));

        // 6. insert_text works even AFTER release (read-only clipboard
        // bridge), and reaches Input.insertText.
        tx.send(RawMessage::Text(
            json!({"kind":"release"}).to_string().into(),
        ))
        .await
        .expect("ws send must succeed on an open socket");
        let reply = next_json(&mut rx).await;
        assert_eq!(reply["kind"], "lease");
        assert_eq!(reply["released"], true);
        let released = next_json(&mut rx).await;
        assert_eq!(released["kind"], "lease");
        assert_eq!(released["controller"], Value::Null);
        tx.send(RawMessage::Text(
            json!({"kind":"input","input":{"type":"insert_text","text":"hello"}})
                .to_string()
                .into(),
        ))
        .await
        .expect("ws send must succeed on an open socket");
        let ack = next_json(&mut rx).await;
        assert_eq!(ack["kind"], "ack");
        assert_eq!(ack["method"], "Input.insertText");

        // 7. Screencast frames fan out to the connected viewer.
        frames
            .send(MultiplexedFrame {
                frame_id: "f1".into(),
                data_base64: "aGVsbG8=".into(),
                metadata: Some(json!({"w": 1280})),
                source_session: Some("page-session-1".into()),
                seq: 7,
            })
            .expect("frame");
        let frame = next_json(&mut rx).await;
        assert_eq!(frame["kind"], "frame");
        assert_eq!(frame["seq"], 7);
        assert_eq!(frame["data_base64"], "aGVsbG8=");
        // The source session is recorded for session-scoped takeover input.
        assert_eq!(
            state.source_session.read().await.clone().as_deref(),
            Some("page-session-1")
        );
    }

    #[tokio::test]
    async fn take_control_is_exclusive_over_ws() {
        let (state, _frames, _sink) = test_state();
        let url = spawn_server(state).await;
        let (mut tx1, stream1) = connect(&url).await;
        let mut rx1 = spawn_reader(stream1).await;
        let (mut tx2, stream2) = connect(&url).await;
        let mut rx2 = spawn_reader(stream2).await;
        let _ = next_json(&mut rx1).await; // initial lease snapshots
        let _ = next_json(&mut rx2).await;

        tx1.send(RawMessage::Text(
            json!({"kind":"take_control"}).to_string().into(),
        ))
        .await
        .expect("send");
        let _ = next_json(&mut rx1).await; // flip announcement
        tx2.send(RawMessage::Text(
            json!({"kind":"take_control"}).to_string().into(),
        ))
        .await
        .expect("send");
        let refused = next_json(&mut rx2).await;
        assert_eq!(refused["kind"], "error");
        assert!(refused["message"].as_str().expect("m").contains("held by"));
    }
}
