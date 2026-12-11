//! Authenticated async CDP Gateway (PSD §3.3 "Authenticated CDP Gateway",
//! TODO M1-04, ADR-014): a loopback-only WebSocket client of the browser's
//! browser-wide DevTools socket with
//! - request/response correlation by monotonic id,
//! - lazy `Target.attachToTarget(flatten=true)` page-session routing
//!   (required by the browser-wide endpoint before any `Page.*` command),
//! - scoped capability tokens with a deny-by-default method policy and
//!   token redaction (see [`super::capability`]),
//! - event broadcast to all subscribers (bounded channel; lag = honest,
//!   surfaced drop signal), and
//! - verified error propagation for remote errors, timeouts, and drops.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::net::TcpStream;
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use super::capability::{self, CapabilityToken, Scope};
use super::message::{parse_incoming, CdpError as WireError, CdpEvent, CdpRequest};

/// How long a single command may await its correlated response.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);

/// Event broadcast capacity. Slow subscribers observe `RecvError::Lagged`
/// (with the count of silently dropped events) instead of blocking the
/// socket reader — backpressure is bounded and honest.
const EVENT_CAPACITY: usize = 1024;

#[derive(Debug, thiserror::Error)]
pub enum CdpError {
    #[error("non-loopback CDP endpoint refused: '{0}' (gateway is loopback-only by default)")]
    NonLoopback(String),

    #[error("failed to connect to CDP socket: {source}")]
    Connect {
        #[source]
        source: tokio_tungstenite::tungstenite::Error,
    },

    #[error("CDP connection closed")]
    ConnectionClosed,

    #[error("scope {scope:?} is not allowed to send '{method}'")]
    Forbidden { scope: Scope, method: String },

    #[error("capability token is unknown or revoked")]
    UnknownToken,

    #[error("no page target found to attach (targetInfos had no type=page entry)")]
    NoPageTarget,

    #[error("'{method}' timed out after {ms}ms")]
    Timeout { method: String, ms: u64 },

    #[error("CDP remote error {code}: {message}")]
    Remote { code: i64, message: String },

    #[error("failed to enqueue command (writer gone)")]
    WriterGone,

    #[error("malformed CDP payload: {0}")]
    Parse(String),
}

/// The useful part of a correlated CDP response.
#[derive(Debug, Clone)]
pub struct CdpReply {
    pub result: Option<Value>,
    pub error: Option<WireError>,
}

impl CdpReply {
    #[must_use]
    pub const fn is_ok(&self) -> bool {
        self.error.is_none()
    }

    /// Map a reply onto the value it carries, or onto a typed error.
    pub fn into_ok(self) -> Result<Value, CdpError> {
        match self.error {
            Some(err) => Err(CdpError::Remote {
                code: err.code,
                message: err.message,
            }),
            None => Ok(self.result.unwrap_or(Value::Null)),
        }
    }
}

/// State shared with the reader/writer tasks and the scoped senders (kept
/// separate from the token registry so socket tasks never hold a strong ref
/// back to `CdpGateway`).
struct Shared {
    pending: Mutex<HashMap<u64, oneshot::Sender<CdpReply>>>,
    event_tx: broadcast::Sender<CdpEvent>,
    cmd_tx: mpsc::Sender<String>,
    closed_tx: watch::Sender<bool>,
    closed_rx: watch::Receiver<bool>,
    next_id: AtomicU64,
    page_session: tokio::sync::Mutex<Option<String>>,
    /// True for a PAGE-LEVEL socket (`/devtools/page/<id>`): CfT 140+
    /// headless builds reject page-domain commands (and never emit page
    /// events) routed by sessionId on the browser-wide socket — the M1-11
    /// gate caught this against the pinned CfT. Direct page sockets need
    /// no attach and no sessionId routing at all.
    page_direct: bool,
}

impl Shared {
    fn fail_all_pending(&self) {
        let mut pending = self.pending.lock().expect("pending lock");
        for (_, tx) in pending.drain() {
            let _ = tx.send(CdpReply {
                result: None,
                error: Some(WireError {
                    code: -1,
                    message: "connection closed before response".to_string(),
                }),
            });
        }
    }

    fn mark_closed(&self) {
        let _ = self.closed_tx.send(true);
        self.fail_all_pending();
    }

    /// Core send: correlation, wire write, timeout, error mapping.
    async fn send_core(
        &self,
        method: &str,
        params: Option<Value>,
        session_id: Option<String>,
    ) -> Result<CdpReply, CdpError> {
        if *self.closed_rx.borrow() {
            return Err(CdpError::ConnectionClosed);
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().expect("pending lock").insert(id, tx);

        let request = CdpRequest {
            id,
            method: method.to_string(),
            params,
            session_id,
        };
        let wire = serde_json::to_string(&request).map_err(|e| CdpError::Parse(e.to_string()))?;

        if self.cmd_tx.send(wire).await.is_err() {
            self.pending.lock().expect("pending lock").remove(&id);
            return Err(CdpError::WriterGone);
        }

        match tokio::time::timeout(RESPONSE_TIMEOUT, rx).await {
            Ok(Ok(reply)) => Ok(reply),
            Ok(Err(_recv)) => Err(CdpError::ConnectionClosed),
            Err(_elapsed) => {
                self.pending.lock().expect("pending lock").remove(&id);
                Err(CdpError::Timeout {
                    method: method.to_string(),
                    ms: RESPONSE_TIMEOUT.as_millis() as u64,
                })
            }
        }
    }

    /// Attach (once) to the first `type=page` target; cache the session.
    async fn ensure_page_session(&self) -> Result<String, CdpError> {
        let mut guard = self.page_session.lock().await;
        if let Some(session) = guard.as_ref() {
            return Ok(session.clone());
        }
        let targets = self
            .send_core("Target.getTargets", None, None)
            .await?
            .into_ok()?;
        let infos = targets
            .get("targetInfos")
            .and_then(|v| v.as_array())
            .ok_or_else(|| {
                CdpError::Parse("Target.getTargets result missing targetInfos".into())
            })?;
        let is_page = |t: &Value| t.get("type").and_then(|v| v.as_str()) == Some("page");
        // M11 audit fix: the agent may open SEVERAL tabs (browser-use's
        // `new_tab`); the screencast shows the ACTIVE tab while the first
        // page target can be a hidden about:blank. Prefer the target the
        // agent itself is ATTACHED to (its current page — exactly what
        // the human takeover sees), falling back to the first page.
        let page_target = infos
            .iter()
            .find(|t| is_page(t) && t.get("attached").and_then(|v| v.as_bool()) == Some(true))
            .or_else(|| infos.iter().find(|t| is_page(t)))
            .and_then(|t| t.get("targetId").and_then(|v| v.as_str()))
            .ok_or(CdpError::NoPageTarget)?;
        let attached = self
            .send_core(
                "Target.attachToTarget",
                Some(serde_json::json!({
                    "targetId": page_target,
                    "flatten": true
                })),
                None,
            )
            .await?
            .into_ok()?;
        let session = attached
            .get("sessionId")
            .and_then(|v| v.as_str())
            .ok_or_else(|| CdpError::Parse("attachToTarget result missing sessionId".into()))?
            .to_string();
        *guard = Some(session.clone());
        Ok(session)
    }

    /// Send with lazy page-session routing for target-scoped domains —
    /// except on a direct page socket, where no routing is needed.
    async fn send_scoped_method(
        &self,
        method: &str,
        params: Option<Value>,
    ) -> Result<CdpReply, CdpError> {
        if self.page_direct {
            return self.send_core(method, params, None).await;
        }
        if needs_session(method) {
            let session = self.ensure_page_session().await?;
            match self
                .send_core(method, params.clone(), Some(session.clone()))
                .await
            {
                Ok(reply) => Ok(reply),
                Err(first) => {
                    // The cached page session can outlive its target (the
                    // agent closes or replaces the tab). Invalidate and
                    // re-resolve ONCE so takeover input never dies with
                    // a stale tab.
                    let stale = match &first {
                        CdpError::Parse(msg) => {
                            msg.contains("session")
                                || msg.contains("Session")
                                || msg.contains("target")
                                || msg.contains("Target")
                        }
                        _ => false,
                    };
                    if stale {
                        *self.page_session.lock().await = None;
                        let session = self.ensure_page_session().await?;
                        self.send_core(method, params, Some(session)).await
                    } else {
                        Err(first)
                    }
                }
            }
        } else {
            self.send_core(method, params, None).await
        }
    }

    /// Subscribe to all CDP events (bounded; lag surfaced, never hidden).
    fn subscribe_events(&self) -> broadcast::Receiver<CdpEvent> {
        self.event_tx.subscribe()
    }
}

/// Domains that must be routed through an attached page session when
/// speaking on the browser-wide socket.
fn needs_session(method: &str) -> bool {
    [
        "Page.",
        "Input.",
        "Emulation.",
        "Runtime.",
        "DOM.",
        "Network.",
    ]
    .iter()
    .any(|prefix| method.starts_with(prefix))
}

/// Extract (host, port, path) from `ws://host[:port][/path]` without a URL
/// crate. Returns `Err` for anything that is not plain `ws://` or whose host
/// is not loopback — checked BEFORE any network I/O.
pub fn parse_loopback_ws_url(url: &str) -> Result<(String, u16, String), CdpError> {
    let rest = url
        .strip_prefix("ws://")
        .ok_or_else(|| CdpError::NonLoopback(url.to_string()))?;
    let (authority, path) = match rest.split_once('/') {
        Some((a, p)) => (a, format!("/{p}")),
        None => (rest, "/".to_string()),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (
            h.to_string(),
            p.parse::<u16>()
                .map_err(|_| CdpError::NonLoopback(url.to_string()))?,
        ),
        None => (authority.to_string(), 80),
    };
    let loopback = matches!(host.as_str(), "127.0.0.1" | "localhost" | "[::1]");
    if !loopback {
        return Err(CdpError::NonLoopback(url.to_string()));
    }
    Ok((host.replace("[::1]", "::1"), port, path))
}

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// The authenticated CDP gateway. Share via `Arc`.
pub struct CdpGateway {
    shared: Arc<Shared>,
    tokens: Mutex<HashMap<String, Scope>>,
    next_token_id: AtomicU64,
}

impl std::fmt::Debug for CdpGateway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CdpGateway")
            .field("closed", &self.is_closed())
            .finish_non_exhaustive()
    }
}

impl CdpGateway {
    /// Connect to a loopback browser-wide DevTools socket
    /// (`ws://127.0.0.1:<port><ws_path>` from DevToolsActivePort).
    pub async fn connect(url: &str) -> Result<Arc<CdpGateway>, CdpError> {
        Self::connect_inner(url, false).await
    }

    /// Connect DIRECTLY to a page-level DevTools socket
    /// (`ws://127.0.0.1:<port>/devtools/page/<id>`): no attach, no
    /// sessionId routing (see `Shared::page_direct`).
    pub async fn connect_page(url: &str) -> Result<Arc<CdpGateway>, CdpError> {
        Self::connect_inner(url, true).await
    }

    async fn connect_inner(url: &str, page_direct: bool) -> Result<Arc<CdpGateway>, CdpError> {
        parse_loopback_ws_url(url)?;
        let (ws, _resp) = tokio_tungstenite::connect_async(url)
            .await
            .map_err(|source| CdpError::Connect { source })?;

        let (cmd_tx, cmd_rx) = mpsc::channel::<String>(64);
        let (event_tx, _) = broadcast::channel(EVENT_CAPACITY);
        let (closed_tx, closed_rx) = watch::channel(false);

        let shared = Arc::new(Shared {
            pending: Mutex::new(HashMap::new()),
            event_tx,
            cmd_tx,
            closed_tx,
            closed_rx,
            next_id: AtomicU64::new(1),
            page_session: tokio::sync::Mutex::new(None),
            page_direct,
        });

        spawn_socket_tasks(ws, Arc::clone(&shared), cmd_rx);

        Ok(Arc::new(CdpGateway {
            shared,
            tokens: Mutex::new(HashMap::new()),
            next_token_id: AtomicU64::new(1),
        }))
    }

    #[must_use]
    pub fn is_closed(&self) -> bool {
        *self.shared.closed_rx.borrow()
    }

    /// Issue a capability token bound to `scope`; valid until revoked.
    pub fn issue_token(&self, scope: Scope) -> CapabilityToken {
        let token = CapabilityToken::new(scope, self.next_token_id.fetch_add(1, Ordering::Relaxed));
        self.tokens
            .lock()
            .expect("token registry lock")
            .insert(token.secret().to_string(), scope);
        token
    }

    /// Revoke a token by its secret; returns whether it was registered.
    pub fn revoke_token(&self, secret: &str) -> bool {
        self.tokens
            .lock()
            .expect("token registry lock")
            .remove(secret)
            .is_some()
    }

    /// Build a scoped sender for a valid (unrevoked) token secret.
    pub fn scoped_sender_for_secret(&self, secret: &str) -> Result<ScopedSender, CdpError> {
        let scope = *self
            .tokens
            .lock()
            .expect("token registry lock")
            .get(secret)
            .ok_or(CdpError::UnknownToken)?;
        Ok(ScopedSender {
            shared: Arc::clone(&self.shared),
            scope,
        })
    }

    /// In-process sender for platform components (multiplexer, recorder,
    /// HAR collector). Never issued over the wire.
    #[must_use]
    pub fn system_sender(&self) -> ScopedSender {
        ScopedSender {
            shared: Arc::clone(&self.shared),
            scope: Scope::System,
        }
    }
}

fn spawn_socket_tasks(ws: WsStream, shared: Arc<Shared>, cmd_rx: mpsc::Receiver<String>) {
    let (mut write, mut read) = ws.split();

    // Writer: serialized requests out; Close when the command channel ends.
    let writer_shared = Arc::clone(&shared);
    tokio::spawn(async move {
        let mut cmd_rx = cmd_rx;
        while let Some(wire) = cmd_rx.recv().await {
            if write.send(Message::text(wire)).await.is_err() {
                writer_shared.mark_closed();
                return;
            }
        }
        let _ = write.close().await;
    });

    // Reader: correlate responses; broadcast events; detect teardown.
    let reader_shared = Arc::clone(&shared);
    tokio::spawn(async move {
        while let Some(msg) = read.next().await {
            match msg {
                Ok(Message::Text(text)) => match parse_incoming(&text) {
                    super::message::Incoming::Response(resp) => {
                        if let Some(tx) = reader_shared
                            .pending
                            .lock()
                            .expect("pending lock")
                            .remove(&resp.id)
                        {
                            let reply = CdpReply {
                                result: resp.result,
                                error: resp.error,
                            };
                            #[cfg(feature = "cdp_debug")]
                            eprintln!(
                                "[cdp-gateway] resp id={} error={:?}",
                                resp.id,
                                reply.error.as_ref().map(|e| (&e.code, &e.message))
                            );
                            let _ = tx.send(reply);
                        }
                    }
                    super::message::Incoming::Event(event) => {
                        #[cfg(feature = "cdp_debug")]
                        eprintln!("[cdp-gateway] event: {}", event.method);
                        // No subscribers = fine (broadcast error ignored).
                        let sent = reader_shared.event_tx.send(event);
                        #[cfg(feature = "cdp_debug")]
                        if sent.is_err() {
                            eprintln!("[cdp-gateway] event dropped: no receivers");
                        }
                        let _ = sent;
                    }
                    super::message::Incoming::Unrecognized(value) => {
                        #[cfg(feature = "cdp_debug")]
                        eprintln!("[cdp-gateway] unrecognized: {}", value);
                        #[cfg(not(feature = "cdp_debug"))]
                        let _ = &value; // honest visibility lives behind cdp_debug
                    }
                },
                Ok(Message::Close(_)) | Err(_) => {
                    reader_shared.mark_closed();
                    return;
                }
                Ok(_) => {} // Ping/Pong/Binary: protocol handles or ignores.
            }
        }
        reader_shared.mark_closed();
    });
}

/// A sender bound to one authenticated `Scope`. Cheap to clone.
#[derive(Clone)]
pub struct ScopedSender {
    shared: Arc<Shared>,
    scope: Scope,
}

impl std::fmt::Debug for ScopedSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScopedSender")
            .field("scope", &self.scope)
            .finish_non_exhaustive()
    }
}

impl ScopedSender {
    /// Scope-checked send. The multiplexer-owned screencast methods are
    /// denied for Agent/Viewer; Viewer's entire surface is `Input.insertText`.
    pub async fn send(&self, method: &str, params: Option<Value>) -> Result<CdpReply, CdpError> {
        if !capability::allows(self.scope, method) {
            return Err(CdpError::Forbidden {
                scope: self.scope,
                method: method.to_string(),
            });
        }
        self.shared.send_scoped_method(method, params).await
    }

    /// Scope-checked send EXPLICITLY routed to a CDP session id (the
    /// flatten sessions `Target.setAutoAttach` hands out for NEW page
    /// targets). Unlike `send`, this never target-routes: the caller
    /// names the session it already owns.
    pub async fn send_session(
        &self,
        method: &str,
        params: Option<Value>,
        session_id: &str,
    ) -> Result<CdpReply, CdpError> {
        if !capability::allows(self.scope, method) {
            return Err(CdpError::Forbidden {
                scope: self.scope,
                method: method.to_string(),
            });
        }
        self.shared
            .send_core(method, params, Some(session_id.to_string()))
            .await
    }

    /// Subscribe to all CDP events (bounded; lag surfaced, never hidden).
    pub fn subscribe_events(&self) -> broadcast::Receiver<CdpEvent> {
        self.shared.subscribe_events()
    }

    #[must_use]
    pub const fn scope(&self) -> Scope {
        self.scope
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cdp::mock::{script_attach, spawn_mock_cdp, MockAction, MockCdp};
    use serde_json::json;
    use std::time::Duration;

    async fn connected_gateway() -> (MockCdp, Arc<CdpGateway>) {
        let mock = spawn_mock_cdp().await;
        let gateway = CdpGateway::connect(&mock.url)
            .await
            .expect("gateway connects to mock");
        (mock, gateway)
    }

    #[tokio::test]
    async fn attach_handshake_routes_page_commands_with_session() {
        let (mock, gateway) = connected_gateway().await;
        let (cap_tx, mut cap_rx) = mpsc::channel(4);
        script_attach(&mock, "T-page-1", "S-1").await;
        mock.perform(MockAction::ExpectMethod {
            method: "Page.navigate",
            result: json!({ "frameId": "F-1" }),
            capture: Some(cap_tx),
        })
        .await;

        let agent = gateway.issue_token(Scope::Agent);
        let sender = gateway
            .scoped_sender_for_secret(agent.secret())
            .expect("agent token valid");
        let reply = sender
            .send(
                "Page.navigate",
                Some(json!({ "url": "https://example.com" })),
            )
            .await
            .expect("send succeeds");
        assert!(reply.is_ok());
        assert_eq!(reply.result.unwrap()["frameId"], "F-1");

        // The navigate request arrived with the attached page session.
        let navigate_req = cap_rx.recv().await.expect("capture");
        assert_eq!(navigate_req["sessionId"], "S-1");
        assert_eq!(navigate_req["params"]["url"], "https://example.com");

        assert_eq!(
            mock.problems(),
            Vec::<String>::new(),
            "mock saw no protocol violations"
        );
    }

    #[tokio::test]
    async fn direct_page_socket_never_routes_session_ids() {
        // M1-11 gate lesson: CfT 140+ headless rejects page-domain
        // sessionId routing on the browser-wide socket. A page-direct
        // gateway sends plain commands — no attach, no sessionId.
        let mock = spawn_mock_cdp().await;
        let gateway = CdpGateway::connect_page(&mock.url)
            .await
            .expect("gateway connects to mock");
        let (cap_tx, mut cap_rx) = mpsc::channel(4);
        mock.perform(MockAction::ExpectMethod {
            method: "Page.startScreencast",
            result: json!({}),
            capture: Some(cap_tx),
        })
        .await;

        let system = gateway.system_sender();
        system
            .send("Page.startScreencast", Some(json!({ "format": "jpeg" })))
            .await
            .expect("send succeeds");

        let req = cap_rx.recv().await.expect("capture");
        assert!(
            req.get("sessionId").is_none(),
            "page-direct must not inject a sessionId: {req}"
        );
        assert_eq!(req["params"]["format"], "jpeg");
        assert_eq!(
            mock.problems(),
            Vec::<String>::new(),
            "mock saw no protocol violations"
        );
    }

    #[tokio::test]
    async fn attach_happens_once_then_session_is_reused() {
        let (mock, gateway) = connected_gateway().await;
        script_attach(&mock, "T-page-1", "S-1").await;
        mock.perform(MockAction::ExpectMethod {
            method: "Page.navigate",
            result: json!({ "frameId": "F-1" }),
            capture: None,
        })
        .await;
        mock.perform(MockAction::ExpectMethod {
            method: "Page.navigate",
            result: json!({ "frameId": "F-2" }),
            capture: None,
        })
        .await;

        let sender = gateway.system_sender();
        sender
            .send("Page.navigate", Some(json!({ "url": "https://a.example" })))
            .await
            .expect("first send");
        sender
            .send("Page.navigate", Some(json!({ "url": "https://b.example" })))
            .await
            .expect("second send reuses the session");

        assert_eq!(
            mock.problems(),
            Vec::<String>::new(),
            "exactly one getTargets+attach, two navigates"
        );
    }

    #[tokio::test]
    async fn scopes_are_enforced_end_to_end() {
        let (mock, gateway) = connected_gateway().await;
        script_attach(&mock, "T-page-1", "S-1").await;
        mock.perform(MockAction::ExpectMethod {
            method: "Input.insertText",
            result: json!({}),
            capture: None,
        })
        .await;

        // Viewer cannot evaluate arbitrary JS.
        let viewer = gateway.issue_token(Scope::Viewer);
        let viewer_sender = gateway
            .scoped_sender_for_secret(viewer.secret())
            .expect("viewer token valid");
        let err = viewer_sender
            .send("Runtime.evaluate", Some(json!({ "expression": "1+1" })))
            .await
            .expect_err("viewer must not evaluate JS");
        assert!(matches!(err, CdpError::Forbidden { .. }), "got {err:?}");

        // Viewer CAN use the Input.insertText bridge (PSD clipboard/IME).
        viewer_sender
            .send("Input.insertText", Some(json!({ "text": "hi" })))
            .await
            .expect("viewer insertText allowed");

        // Agent cannot touch the multiplexer-owned screencast.
        let agent = gateway.issue_token(Scope::Agent);
        let agent_sender = gateway
            .scoped_sender_for_secret(agent.secret())
            .expect("agent token valid");
        let err = agent_sender
            .send("Page.startScreencast", Some(json!({ "format": "jpeg" })))
            .await
            .expect_err("agent must not own screencast");
        assert!(matches!(err, CdpError::Forbidden { .. }), "got {err:?}");

        assert_eq!(mock.problems(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn unknown_and_revoked_tokens_are_rejected() {
        let (mock, gateway) = connected_gateway().await;
        let token = gateway.issue_token(Scope::Agent);
        assert!(gateway.revoke_token(token.secret()));
        assert!(
            !gateway.revoke_token(token.secret()),
            "second revoke is false"
        );
        let err = gateway
            .scoped_sender_for_secret(token.secret())
            .expect_err("revoked token rejected");
        assert!(matches!(err, CdpError::UnknownToken));
        let err = gateway
            .scoped_sender_for_secret("not-a-token")
            .expect_err("bogus token rejected");
        assert!(matches!(err, CdpError::UnknownToken));
        let _ = mock; // socket unused in this test
    }

    #[tokio::test]
    async fn events_broadcast_to_all_subscribers() {
        let (mock, gateway) = connected_gateway().await;
        let system = gateway.system_sender();
        let mut sub_a = system.subscribe_events();
        let mut sub_b = system.subscribe_events();

        mock.perform(MockAction::Emit(
            json!({
                "method": "Page.screencastFrame",
                "sessionId": "S-1",
                "params": { "frameId": "frame-9", "data": "ZGF0YQ==",
                            "metadata": { "pageScaleFactor": 1.0 } }
            })
            .to_string(),
        ))
        .await;

        for sub in [&mut sub_a, &mut sub_b] {
            let event = tokio::time::timeout(Duration::from_secs(2), sub.recv())
                .await
                .expect("event arrives")
                .expect("broadcast ok");
            assert_eq!(event.method, "Page.screencastFrame");
            assert_eq!(event.session_id.as_deref(), Some("S-1"));
            let frame =
                crate::cdp::message::ScreencastFrame::try_from(&event).expect("decodes to frame");
            assert_eq!(frame.frame_id, "frame-9");
            assert_eq!(frame.data_base64, "ZGF0YQ==");
        }
        assert_eq!(mock.problems(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn remote_error_is_surfaced_not_swallowed() {
        let (mock, gateway) = connected_gateway().await;
        script_attach(&mock, "T-page-1", "S-1").await;
        mock.perform(MockAction::ExpectMethodError {
            method: "Page.navigate",
            code: -32000,
            message: "denied by policy",
        })
        .await;

        let sender = gateway.system_sender();
        let reply = sender
            .send("Page.navigate", Some(json!({ "url": "https://x" })))
            .await
            .expect("transport fine");
        assert!(!reply.is_ok());
        let err = reply.into_ok().expect_err("remote error maps");
        let CdpError::Remote { code, message } = err else {
            panic!("wrong variant: {err:?}");
        };
        assert_eq!(code, -32000);
        assert_eq!(message, "denied by policy");
        assert_eq!(mock.problems(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn connection_drop_fails_pending_and_later_sends() {
        let (mock, gateway) = connected_gateway().await;
        script_attach(&mock, "T-page-1", "S-1").await;
        // The mock's script ends here; dropping it closes the socket.
        drop(mock);

        let sender = gateway.system_sender();
        // Depending on where the close lands, the send either errs directly
        // or returns a drained pending reply carrying the close error — both
        // are honest failure modes.
        match sender
            .send("Page.navigate", Some(json!({ "url": "https://x" })))
            .await
        {
            Err(CdpError::ConnectionClosed | CdpError::WriterGone) => {}
            Ok(reply) => assert!(!reply.is_ok(), "a closed socket must not report success"),
            Err(other) => panic!("unexpected error variant: {other:?}"),
        }
        assert!(gateway.is_closed(), "gateway must observe the drop");
    }

    #[test]
    fn loopback_url_parsing_refuses_everything_else() {
        assert!(parse_loopback_ws_url("ws://127.0.0.1:9222/devtools/browser/x").is_ok());
        assert!(parse_loopback_ws_url("ws://localhost:9222/devtools").is_ok());
        let (host, port, path) =
            parse_loopback_ws_url("ws://[::1]:9223/devtools/browser/y").expect("ipv6 loopback");
        assert_eq!(host, "::1");
        assert_eq!(port, 9223);
        assert_eq!(path, "/devtools/browser/y");
        // Default port when absent.
        assert_eq!(parse_loopback_ws_url("ws://127.0.0.1").unwrap().1, 80);
        for bad in [
            "ws://10.0.0.5:9222/devtools",    // RFC1918
            "ws://example.com:9222/devtools", // public host
            "wss://127.0.0.1:9222/devtools",  // wrong scheme
            "http://127.0.0.1:9222",          // wrong scheme
            "ws://127.0.0.1:notaport",        // garbage port
        ] {
            let err = parse_loopback_ws_url(bad).expect_err(bad);
            assert!(matches!(err, CdpError::NonLoopback(_)), "got {err:?}");
        }
    }

    #[tokio::test]
    async fn non_loopback_connect_never_touches_the_network() {
        // Refusal happens during URL validation, before any I/O.
        let err = CdpGateway::connect("ws://169.254.169.254:9222/devtools/browser")
            .await
            .expect_err("metadata endpoint refused");
        let CdpError::NonLoopback(url) = err else {
            panic!("wrong variant");
        };
        assert!(url.contains("169.254.169.254"));
    }
    #[tokio::test]
    async fn har_collector_gathers_from_the_real_event_broadcast() {
        // M6-05 (ADR-056): the collector consumes the SAME broadcast the
        // other fan-outs use — real mock socket, real wire frames.
        let (mock, gateway) = connected_gateway().await;
        let system = gateway.system_sender();
        let mut events = system.subscribe_events();

        let mut har = crate::har::HarCollector::new();
        let har_task = tokio::spawn(async move {
            for _ in 0..3 {
                let event = tokio::time::timeout(std::time::Duration::from_secs(2), events.recv())
                    .await
                    .expect("event arrives in time")
                    .expect("broadcast ok");
                har.observe(&event);
            }
            har
        });

        // Request with a credential header -> response -> an unrelated
        // failure, exactly as the browser emits them.
        mock.perform(MockAction::Emit(
            json!({
                "method": "Network.requestWillBeSent",
                "sessionId": "S-1",
                "params": {
                    "requestId": "R-7",
                    "timestamp": 10.0,
                    "wallTime": 1_700_000_000.0,
                    "request": {"url": "https://h.example/wire", "method": "POST",
                                "headers": {"Authorization": "Bearer wire-secret", "X-Ok": "yes"}}
                }
            })
            .to_string(),
        ))
        .await;
        mock.perform(MockAction::Emit(
            json!({
                "method": "Network.responseReceived",
                "sessionId": "S-1",
                "params": {
                    "requestId": "R-7",
                    "timestamp": 10.4,
                    "response": {"status": 201, "statusText": "Created",
                                 "mimeType": "application/json",
                                 "headers": {"Set-Cookie": "w=1"}}
                }
            })
            .to_string(),
        ))
        .await;
        mock.perform(MockAction::Emit(
            json!({
                "method": "Network.loadingFailed",
                "sessionId": "S-1",
                "params": {"requestId": "R-9", "errorText": "net::ERR_TIMED_OUT", "type": "Fetch"}
            })
            .to_string(),
        ))
        .await;

        let har = har_task.await.expect("collector task");
        // Three events, TWO entries: request+response collapse into the
        // R-7 entry (keyed by requestId), the unmatched R-9 failure
        // becomes a standalone failed entry.
        assert_eq!(har.len(), 2, "request collapses, failure stands alone");
        let doc = har.to_har_value();
        assert_eq!(doc["log"]["version"], "1.2");
        let entries = doc["log"]["entries"].as_array().expect("entries");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["request"]["url"], "https://h.example/wire");
        assert_eq!(entries[0]["request"]["headers"][0]["value"], "[REDACTED]");
        assert_eq!(entries[0]["response"]["status"], 201);
        let time = entries[0]["time"].as_f64().expect("time");
        assert!((time - 400.0).abs() < 0.001, "f64 timestamp diff: {time}");
        assert_eq!(entries[1]["response"]["status"], 0);
        assert_eq!(entries[1]["_error"], "net::ERR_TIMED_OUT");
        let rendered = doc.to_string();
        assert!(
            !rendered.contains("wire-secret"),
            "credential leaked over the wire path"
        );
        assert!(!rendered.contains("w=1"));
        assert_eq!(mock.problems(), Vec::<String>::new());
    }
}
