//! CDP wire types (Chrome DevTools Protocol JSON), parsing, and secret
//! redaction (PSD §3.3, task M1-04, ADR-014).

use serde_json::Value;

/// A CDP command we send. `session_id` routes browser-wide-socket commands
/// to an attached page target (flat protocol: `Target.attachToTarget`).
#[derive(Debug, Clone, serde::Serialize)]
pub struct CdpRequest {
    pub id: u64,
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
    #[serde(rename = "sessionId", skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

/// CDP protocol error object.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct CdpError {
    pub code: i64,
    pub message: String,
}

/// A correlated CDP response.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct CdpResponse {
    pub id: u64,
    #[serde(default)]
    pub result: Option<Value>,
    #[serde(default)]
    pub error: Option<CdpError>,
}

/// A CDP event. `session_id` is present for target-routed events on the
/// browser-wide socket.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct CdpEvent {
    pub method: String,
    #[serde(default)]
    pub params: Value,
    #[serde(rename = "sessionId", default)]
    pub session_id: Option<String>,
}

/// Everything the browser socket can send us.
#[derive(Debug, Clone)]
pub enum Incoming {
    Response(CdpResponse),
    Event(CdpEvent),
    /// Valid JSON that matches neither shape (logged by callers, never
    /// silently dropped).
    Unrecognized(Value),
}

/// Classify one text frame of the CDP socket.
#[must_use]
pub fn parse_incoming(text: &str) -> Incoming {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return Incoming::Unrecognized(Value::String(text.to_string()));
    };
    if value.get("method").is_some() && value.get("id").is_none() {
        if let Ok(event) = serde_json::from_value::<CdpEvent>(value.clone()) {
            return Incoming::Event(event);
        }
        return Incoming::Unrecognized(value);
    }
    if value.get("id").is_some() {
        // A response must carry exactly one of result/error; a frame with
        // both id and method (or neither) is not a valid CDP shape.
        if value.get("method").is_none()
            && (value.get("result").is_some() || value.get("error").is_some())
        {
            if let Ok(response) = serde_json::from_value::<CdpResponse>(value.clone()) {
                return Incoming::Response(response);
            }
        }
    }
    Incoming::Unrecognized(value)
}

/// A decoded `Page.screencastFrame` event payload.
#[derive(Debug, Clone, PartialEq)]
pub struct ScreencastFrame {
    /// Legacy (pre-158) wire `frameId` (string). Empty on 158+ wires.
    pub frame_id: String,
    /// Chromium 158+: the event's `sessionId` IS the frame number
    /// (integer), and `screencastFrameAck` wants `{sessionId: <int>}`.
    pub frame_number: Option<i64>,
    /// Base64-encoded JPEG/PNG bytes exactly as CDP delivered them.
    pub data_base64: String,
    pub metadata: Option<Value>,
    /// The CDP PAGE session that produced this frame (event ENVELOPE
    /// `sessionId`) — i.e. the tab the screencast shows. Takeover input
    /// must be dispatched into THIS session so the human steers exactly
    /// what they see, whatever `new_tab` did to target order.
    pub source_session: Option<String>,
}

impl TryFrom<&CdpEvent> for ScreencastFrame {
    type Error = ();

    fn try_from(event: &CdpEvent) -> Result<Self, Self::Error> {
        if event.method != "Page.screencastFrame" {
            return Err(());
        }
        // data is required on every wire generation.
        let data_base64 = event
            .params
            .get("data")
            .and_then(|v| v.as_str())
            .ok_or(())?
            .to_string();
        let frame_id = event
            .params
            .get("frameId")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        // 158+: `sessionId` inside the event params is the frame number
        // (integer) — NOT the target session (which lives on the event
        // envelope, `CdpEvent.session_id`).
        let frame_number = event.params.get("sessionId").and_then(|v| v.as_i64());
        if frame_id.is_empty() && frame_number.is_none() {
            return Err(());
        }
        let metadata = event.params.get("metadata").cloned();
        Ok(Self {
            frame_id,
            frame_number,
            data_base64,
            metadata,
            source_session: event.session_id.clone(),
        })
    }
}

/// Replace every occurrence of every secret in `text` with `"[REDACTED]"`.
/// Used on anything gateway-adjacent that could ever be logged or persisted;
/// secrets are the capability tokens and user-configured canary values.
#[must_use]
pub fn redact(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_string();
    for secret in secrets {
        if secret.is_empty() {
            continue;
        }
        out = out.replace(secret, "[REDACTED]");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_response_event_and_garbage() {
        let resp = parse_incoming(r#"{"id":7,"result":{"frameId":"f1"}}"#);
        assert!(matches!(resp, Incoming::Response(r) if r.id == 7 && r.error.is_none()));

        let err_resp = parse_incoming(r#"{"id":8,"error":{"code":-32601,"message":"x"}}"#);
        assert!(
            matches!(err_resp, Incoming::Response(r) if r.error.as_ref().map(|e| e.code) == Some(-32601))
        );

        let event = parse_incoming(
            r#"{"method":"Page.screencastFrame","sessionId":"S1","params":{"frameId":"f9","data":"AAA"}}"#,
        );
        match event {
            Incoming::Event(e) => {
                assert_eq!(e.method, "Page.screencastFrame");
                assert_eq!(e.session_id.as_deref(), Some("S1"));
            }
            other => panic!("expected event, got {other:?}"),
        }

        assert!(matches!(
            parse_incoming("{not json"),
            Incoming::Unrecognized(_)
        ));
        // An event that also carries "id" is not a valid CDP shape.
        assert!(matches!(
            parse_incoming(r#"{"id":1,"method":"X","params":{}}"#),
            Incoming::Unrecognized(_)
        ));
    }

    #[test]
    fn request_serializes_session_id_and_omits_nones() {
        let req = CdpRequest {
            id: 1,
            method: "Page.navigate".to_string(),
            params: Some(serde_json::json!({"url": "https://example.com"})),
            session_id: Some("S1".to_string()),
        };
        let json = serde_json::to_string(&req).unwrap();
        assert!(json.contains(r#""sessionId":"S1""#));
        let bare = CdpRequest {
            id: 2,
            method: "Target.getTargets".to_string(),
            params: None,
            session_id: None,
        };
        let json = serde_json::to_string(&bare).unwrap();
        assert!(!json.contains("sessionId"));
        assert!(!json.contains("params"));
    }

    #[test]
    fn screencast_frame_decodes_and_rejects_other_events() {
        let event = CdpEvent {
            method: "Page.screencastFrame".to_string(),
            params: serde_json::json!({
                "frameId": "frame-1",
                "data": "aGVsbG8=",
                "metadata": {"offsetTop": 0, "pageScaleFactor": 1.0}
            }),
            session_id: Some("S1".to_string()),
        };
        let frame = ScreencastFrame::try_from(&event).expect("decodes");
        assert_eq!(frame.frame_id, "frame-1");
        assert_eq!(frame.data_base64, "aGVsbG8=");
        assert!(frame.metadata.is_some());

        let wrong = CdpEvent {
            method: "Page.frameStartedLoading".to_string(),
            params: serde_json::json!({"frameId": "frame-1"}),
            session_id: None,
        };
        assert!(ScreencastFrame::try_from(&wrong).is_err());
    }

    #[test]
    fn screencast_frame_decodes_chromium_158_shape() {
        // Chromium 158 (live protocol): the event's params carry the frame
        // NUMBER as an integer `sessionId` — no string frameId. Caught by
        // the M1-11 gate against the pinned CfT (see ADR-021).
        let event = CdpEvent {
            method: "Page.screencastFrame".to_string(),
            params: serde_json::json!({
                "sessionId": 7,
                "data": "aGVsbG8=",
                "metadata": {"offsetTop": 0, "pageScaleFactor": 1.0}
            }),
            session_id: None, // page-direct socket: no target session
        };
        let frame = ScreencastFrame::try_from(&event).expect("decodes 158 shape");
        assert!(frame.frame_id.is_empty(), "legacy frameId absent");
        assert_eq!(frame.frame_number, Some(7));
        assert_eq!(frame.data_base64, "aGVsbG8=");

        // Neither shape present → reject (never fabricate a frame).
        let bare = CdpEvent {
            method: "Page.screencastFrame".to_string(),
            params: serde_json::json!({"data": "aGVsbG8="}),
            session_id: None,
        };
        assert!(ScreencastFrame::try_from(&bare).is_err());
    }

    #[test]
    fn redaction_scrubs_every_secret_and_keeps_rest() {
        let secrets = vec![
            "tok_deadbeef".to_string(),
            "canary-value-42".to_string(),
            String::new(), // empty secrets must be ignored
        ];
        let text = "GET /?token=tok_deadbeef canary-value-42 untouched";
        let out = redact(text, &secrets);
        assert_eq!(out, "GET /?token=[REDACTED] [REDACTED] untouched");
    }
}
