//! Human input dispatch over the CDP Gateway (PSD §3.3, M1-09, ADR-019).
//!
//! The human controller's WS messages arrive as typed `HumanInput` events
//! in CSS coordinates and are mapped onto the exact `Input.*` surface the
//! `Controller` scope allows. Policy lives here (lease + viewport);
//! enforcement lives in the gateway scope check — a human can only ever
//! reach `Input.dispatchMouseEvent`, `Input.dispatchKeyEvent`,
//! `Input.dispatchTouchEvent` and `Input.insertText`, and only while the
//! `ControlLease` is human-held. Read-only viewers keep the clipboard/
//! IME bridge (`Input.insertText`) exclusively.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::control_lease::ControlLease;

#[derive(Debug, thiserror::Error)]
pub enum InputDispatchError {
    #[error("human input is refused: control is held by the agent (viewport locked)")]
    AgentHoldsControl,

    #[error("coordinate ({x}, {y}) is outside the session viewport {w}x{h}")]
    OutsideViewport { x: i64, y: i64, w: u32, h: u32 },

    #[error("unknown input kind: {0}")]
    UnknownKind(String),

    #[error("malformed input payload: {0}")]
    Malformed(String),
}

/// A session viewport in CSS pixels (the screencast clamp, mirrored).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Viewport {
    pub width: u32,
    pub height: u32,
}

/// One human input event. Coordinates are CSS pixels relative to the
/// live viewer canvas (whose top-left is the page's (0, 0)).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HumanInput {
    /// mousePressed | mouseReleased | mouseMoved | mouseClicked
    Mouse {
        event_type: String,
        x: i64,
        y: i64,
        button: Option<String>,
        click_count: Option<u32>,
    },
    /// keyDown | keyUp | char
    Key {
        event_type: String,
        key: Option<String>,
        code: Option<String>,
        text: Option<String>,
        modifiers: Option<u32>,
    },
    Wheel {
        delta_x: i64,
        delta_y: i64,
        x: i64,
        y: i64,
    },
    /// IME / clipboard bridge — the ONLY input a read-only viewer sends.
    InsertText { text: String },
}

impl HumanInput {
    /// Parse from the viewer's JSON message (`{"kind":"input", ...}`).
    ///
    /// # Errors
    /// Unknown kinds and malformed payloads surface typed errors — the
    /// bridge forwards them to the client instead of guessing.
    pub fn from_message(msg: &Value) -> Result<Self, InputDispatchError> {
        let kind = msg
            .get("kind")
            .and_then(Value::as_str)
            .ok_or_else(|| InputDispatchError::Malformed("missing kind".into()))?;
        if kind != "input" {
            return Err(InputDispatchError::UnknownKind(kind.to_string()));
        }
        let input = msg
            .get("input")
            .ok_or_else(|| InputDispatchError::Malformed("missing input".into()))?;
        serde_json::from_value(input.clone())
            .map_err(|e| InputDispatchError::Malformed(e.to_string()))
    }
}

/// Map a validated input to its CDP method + params.
fn cdp_call(input: &HumanInput, viewport: Viewport) -> Result<(String, Value), InputDispatchError> {
    let in_viewport = |x: i64, y: i64| -> Result<(), InputDispatchError> {
        if x < 0 || y < 0 || x > i64::from(viewport.width) || y > i64::from(viewport.height) {
            return Err(InputDispatchError::OutsideViewport {
                x,
                y,
                w: viewport.width,
                h: viewport.height,
            });
        }
        Ok(())
    };
    match input {
        HumanInput::Mouse {
            event_type,
            x,
            y,
            button,
            click_count,
        } => {
            in_viewport(*x, *y)?;
            let mut params = json!({
                "type": event_type,
                "x": x,
                "y": y,
            });
            if let Some(b) = button {
                params["button"] = json!(b);
            }
            if let Some(c) = click_count {
                params["clickCount"] = json!(c);
            }
            Ok(("Input.dispatchMouseEvent".to_string(), params))
        }
        HumanInput::Wheel {
            delta_x,
            delta_y,
            x,
            y,
        } => {
            in_viewport(*x, *y)?;
            Ok((
                "Input.dispatchMouseEvent".to_string(),
                json!({
                    "type": "mouseWheel",
                    "x": x,
                    "y": y,
                    "deltaX": delta_x,
                    "deltaY": delta_y,
                }),
            ))
        }
        HumanInput::Key {
            event_type,
            key,
            code,
            text,
            modifiers,
        } => {
            let mut params = json!({ "type": event_type });
            if let Some(k) = key {
                params["key"] = json!(k);
            }
            if let Some(c) = code {
                params["code"] = json!(c);
            }
            if let Some(t) = text {
                params["text"] = json!(t);
            }
            if let Some(m) = modifiers {
                params["modifiers"] = json!(m);
            }
            // Chromium's renderer needs the virtual key code: text
            // insertion (typed characters into inputs) is dropped for
            // key events with keyCode 0 — Tab/Enter kept working because
            // their DEFAULT handlers don't need it (runs 37-42 evidence).
            let vk = match key.as_deref() {
                Some("Tab") => 9,
                Some("Enter") => 13,
                Some("Backspace") => 8,
                Some("Escape") => 27,
                Some("ArrowLeft") => 37,
                Some("ArrowUp") => 38,
                Some("ArrowRight") => 39,
                Some("ArrowDown") => 40,
                _ => text
                    .as_deref()
                    .and_then(|t| t.chars().next())
                    .map(|c| (c.to_ascii_uppercase() as u8) as i64)
                    .unwrap_or(0),
            };
            params["windowsVirtualKeyCode"] = json!(vk);
            params["nativeVirtualKeyCode"] = json!(vk);
            Ok(("Input.dispatchKeyEvent".to_string(), params))
        }
        HumanInput::InsertText { text } => {
            Ok(("Input.insertText".to_string(), json!({ "text": text })))
        }
    }
}

/// The human input channel: validates, gates, and emits CDP calls.
pub struct InputDispatcher {
    viewport: Viewport,
}

impl InputDispatcher {
    #[must_use]
    pub const fn new(viewport: Viewport) -> Self {
        Self { viewport }
    }

    #[must_use]
    pub const fn viewport(&self) -> Viewport {
        self.viewport
    }

    /// Validate and gate one input, returning the CDP (method, params)
    /// to send. `InsertText` is allowed even while the viewer is
    /// read-only (clipboard/IME bridge); every other input requires the
    /// human controller lease.
    ///
    /// # Errors
    /// `AgentHoldsControl` while the viewport is locked;
    /// `OutsideViewport` for clamped-out coordinates; mapping errors for
    /// malformed payloads.
    pub fn gate(
        &self,
        lease: &ControlLease,
        input: &HumanInput,
    ) -> Result<(String, Value), InputDispatchError> {
        let is_text_bridge = matches!(input, HumanInput::InsertText { .. });
        if !lease.human_input_allowed() && !is_text_bridge {
            return Err(InputDispatchError::AgentHoldsControl);
        }
        cdp_call(input, self.viewport)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control_lease::Controller;
    use core_domain::LbapId;

    fn dispatcher() -> InputDispatcher {
        InputDispatcher::new(Viewport {
            width: 1280,
            height: 720,
        })
    }

    fn agent_lease() -> ControlLease {
        let mut lease = ControlLease::new(LbapId::generate());
        lease.acquire(Controller::Agent).expect("agent");
        lease
    }

    fn human_lease() -> ControlLease {
        let mut lease = ControlLease::new(LbapId::generate());
        lease.acquire(Controller::Human).expect("human");
        lease
    }

    #[test]
    fn mouse_maps_to_dispatch_with_css_coordinates() {
        let lease = human_lease();
        let (method, params) = dispatcher()
            .gate(
                &lease,
                &HumanInput::Mouse {
                    event_type: "mousePressed".into(),
                    x: 400,
                    y: 300,
                    button: Some("left".into()),
                    click_count: Some(1),
                },
            )
            .expect("dispatch");
        assert_eq!(method, "Input.dispatchMouseEvent");
        assert_eq!(params["type"], "mousePressed");
        assert_eq!(params["x"], 400);
        assert_eq!(params["y"], 300);
        assert_eq!(params["button"], "left");
        assert_eq!(params["clickCount"], 1);
    }

    #[test]
    fn wheel_maps_to_mouse_wheel_dispatch() {
        let lease = human_lease();
        let (method, params) = dispatcher()
            .gate(
                &lease,
                &HumanInput::Wheel {
                    delta_x: 0,
                    delta_y: -120,
                    x: 10,
                    y: 20,
                },
            )
            .expect("dispatch");
        assert_eq!(method, "Input.dispatchMouseEvent");
        assert_eq!(params["type"], "mouseWheel");
        assert_eq!(params["deltaY"], -120);
    }

    #[test]
    fn key_maps_to_dispatch_key_event() {
        let lease = human_lease();
        let (method, params) = dispatcher()
            .gate(
                &lease,
                &HumanInput::Key {
                    event_type: "keyDown".into(),
                    key: Some("Enter".into()),
                    code: Some("Enter".into()),
                    text: Some("\r".into()),
                    modifiers: None,
                },
            )
            .expect("dispatch");
        assert_eq!(method, "Input.dispatchKeyEvent");
        assert_eq!(params["key"], "Enter");
        assert_eq!(params["text"], "\r");
    }

    #[test]
    fn agent_held_lease_refuses_everything_but_the_text_bridge() {
        let lease = agent_lease();
        let d = dispatcher();
        let refused = d.gate(
            &lease,
            &HumanInput::Mouse {
                event_type: "mouseMoved".into(),
                x: 1,
                y: 1,
                button: None,
                click_count: None,
            },
        );
        assert!(matches!(
            refused,
            Err(InputDispatchError::AgentHoldsControl)
        ));
        // The clipboard/IME bridge is the read-only allowance (PSD §3.3).
        let (method, _) = d
            .gate(
                &lease,
                &HumanInput::InsertText {
                    text: "pasted".into(),
                },
            )
            .expect("text bridge allowed read-only");
        assert_eq!(method, "Input.insertText");
    }

    #[test]
    fn out_of_viewport_coordinates_are_refused_with_bounds() {
        let lease = human_lease();
        let refused = dispatcher().gate(
            &lease,
            &HumanInput::Mouse {
                event_type: "mousePressed".into(),
                x: 2000,
                y: 50,
                button: Some("left".into()),
                click_count: Some(1),
            },
        );
        assert!(matches!(
            refused,
            Err(InputDispatchError::OutsideViewport {
                x: 2000,
                w: 1280,
                ..
            })
        ));
        let negative = dispatcher().gate(
            &lease,
            &HumanInput::Wheel {
                delta_x: 0,
                delta_y: 10,
                x: -1,
                y: 5,
            },
        );
        assert!(matches!(
            negative,
            Err(InputDispatchError::OutsideViewport { .. })
        ));
    }

    #[test]
    fn message_parsing_is_typed_and_loud() {
        let ok = HumanInput::from_message(&serde_json::json!({
            "kind": "input",
            "input": { "type": "mouse", "event_type": "mousePressed", "x": 1, "y": 2 }
        }))
        .expect("parsed");
        assert_eq!(
            ok,
            HumanInput::Mouse {
                event_type: "mousePressed".into(),
                x: 1,
                y: 2,
                button: None,
                click_count: None,
            }
        );
        for bad in [
            serde_json::json!({ "kind": "zoom", "level": 2 }),
            serde_json::json!({ "kind": "input" }),
            serde_json::json!({ "kind": "input", "input": { "type": "nonsense" } }),
            serde_json::json!({}),
        ] {
            assert!(HumanInput::from_message(&bad).is_err(), "{bad}");
        }
    }
}
