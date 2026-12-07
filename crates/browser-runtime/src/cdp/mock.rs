//! Test-only mock CDP browser socket (behind `#[cfg(test)]`): a real
//! WebSocket server speaking the DevTools protocol, driven by scripted
//! actions, so gateway/multiplexer logic is tested over actual WS I/O with
//! no Chromium and no network.
#![cfg(any(test, feature = "test-mock"))]

use std::sync::{Arc, Mutex};

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{timeout, Duration};
use tokio_tungstenite::tungstenite::Message;

/// What the test script wants the mock to do next.
pub enum MockAction {
    /// Send a raw text frame (events, unsolicited messages).
    Emit(String),
    /// Read the next command; assert its method; reply `{id, result}`.
    /// Captures the full request JSON when a channel is provided.
    ExpectMethod {
        method: &'static str,
        result: Value,
        capture: Option<mpsc::Sender<Value>>,
    },
    /// Read the next command; assert its method; reply with a CDP error.
    ExpectMethodError {
        method: &'static str,
        code: i64,
        message: &'static str,
    },
    /// Fires when every earlier action has been processed — a test-side
    /// synchronization point (e.g. before asserting broadcast lag).
    Barrier(oneshot::Sender<()>),
}

/// A running mock browser socket. Dropping it closes the socket.
pub struct MockCdp {
    pub url: String,
    actions: Option<mpsc::Sender<MockAction>>,
    problems: Arc<Mutex<Vec<String>>>,
}

impl MockCdp {
    /// Protocol-assertion failures observed so far (empty = clean).
    pub fn problems(&self) -> Vec<String> {
        self.problems.lock().expect("mock problems lock").clone()
    }

    pub async fn perform(&self, action: MockAction) {
        self.actions
            .as_ref()
            .expect("actions channel open")
            .send(action)
            .await
            .expect("mock task alive");
    }

    /// Wait until the mock has processed every action queued so far.
    pub async fn barrier(&self) {
        let (tx, rx) = oneshot::channel();
        self.perform(MockAction::Barrier(tx)).await;
        tokio::time::timeout(Duration::from_secs(5), rx)
            .await
            .expect("barrier fires")
            .expect("barrier sender");
    }
}

/// Spawn a mock CDP browser-wide socket on a random loopback port.
pub async fn spawn_mock_cdp() -> MockCdp {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let port = listener.local_addr().expect("addr").port();
    let (tx, mut rx) = mpsc::channel::<MockAction>(64);
    let problems = Arc::new(Mutex::new(Vec::new()));
    let problems_task = Arc::clone(&problems);

    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("mock accept");
        let mut ws = tokio_tungstenite::accept_async(stream)
            .await
            .expect("mock ws handshake");

        let fail = |problems: &Mutex<Vec<String>>, msg: String| {
            problems.lock().expect("mock problems lock").push(msg);
        };

        while let Some(action) = rx.recv().await {
            if std::env::var("LBAP_MOCK_TRACE").is_ok() {
                let label = match &action {
                    MockAction::Emit(t) => format!("Emit({t})"),
                    MockAction::ExpectMethod { method, .. } => format!("ExpectMethod({method})"),
                    MockAction::ExpectMethodError { method, .. } => {
                        format!("ExpectMethodError({method})")
                    }
                    MockAction::Barrier(_) => "Barrier".to_string(),
                };
                eprintln!("[mock] action: {label}");
            }
            match action {
                MockAction::Emit(text) => {
                    if ws.send(Message::text(text)).await.is_err() {
                        fail(&problems_task, "mock failed to emit".to_string());
                    }
                }
                MockAction::ExpectMethod {
                    method,
                    result,
                    capture,
                } => {
                    let incoming = timeout(Duration::from_secs(5), ws.next()).await;
                    let Ok(Some(Ok(Message::Text(text)))) = incoming else {
                        fail(
                            &problems_task,
                            format!("mock timed out waiting for {method}"),
                        );
                        continue;
                    };
                    let Ok(req) = serde_json::from_str::<Value>(&text) else {
                        fail(&problems_task, format!("mock got non-JSON: {text}"));
                        continue;
                    };
                    let got = req
                        .get("method")
                        .and_then(|m| m.as_str())
                        .unwrap_or("<no method>");
                    if got != method {
                        fail(
                            &problems_task,
                            format!("mock expected {method}, got {got}: {req}"),
                        );
                    }
                    if let Some(cap) = capture {
                        let _ = cap.send(req.clone()).await;
                    }
                    let id = req.get("id").and_then(|i| i.as_u64()).unwrap_or(0);
                    let reply = json!({ "id": id, "result": result });
                    if ws.send(Message::text(reply.to_string())).await.is_err() {
                        fail(&problems_task, format!("mock failed replying to {method}"));
                    }
                }
                MockAction::ExpectMethodError {
                    method,
                    code,
                    message,
                } => {
                    let incoming = timeout(Duration::from_secs(5), ws.next()).await;
                    let Ok(Some(Ok(Message::Text(text)))) = incoming else {
                        fail(
                            &problems_task,
                            format!("mock timed out waiting for {method}"),
                        );
                        continue;
                    };
                    let Ok(req) = serde_json::from_str::<Value>(&text) else {
                        fail(&problems_task, format!("mock got non-JSON: {text}"));
                        continue;
                    };
                    let got = req
                        .get("method")
                        .and_then(|m| m.as_str())
                        .unwrap_or("<no method>");
                    if got != method {
                        fail(
                            &problems_task,
                            format!("mock expected {method}, got {got}: {req}"),
                        );
                    }
                    let id = req.get("id").and_then(|i| i.as_u64()).unwrap_or(0);
                    let reply = json!({
                        "id": id,
                        "error": { "code": code, "message": message }
                    });
                    if ws.send(Message::text(reply.to_string())).await.is_err() {
                        fail(&problems_task, format!("mock failed erroring {method}"));
                    }
                }
                MockAction::Barrier(done) => {
                    let _ = done.send(());
                }
            }
        }
        // Script ended: close the socket politely.
        let _ = ws.close(None).await;
    });

    MockCdp {
        url: format!("ws://127.0.0.1:{port}/devtools/browser/mock-uuid"),
        actions: Some(tx),
        problems,
    }
}

/// Standard three-step attach script: targets listing → attach → the command
/// under test arrives with `sessionId == "S-1"`.
pub async fn script_attach(mock: &MockCdp, page_target: &str, session: &str) {
    mock.perform(MockAction::ExpectMethod {
        method: "Target.getTargets",
        result: json!({ "targetInfos": [
            { "targetId": "T-other", "type": "iframe" },
            { "targetId": page_target, "type": "page" }
        ]}),
        capture: None,
    })
    .await;
    mock.perform(MockAction::ExpectMethod {
        method: "Target.attachToTarget",
        result: json!({ "sessionId": session }),
        capture: None,
    })
    .await;
}
