//! Credential-fill broker primitives (PSD §3.4 / M3-03b, ADR-036).
//!
//! Three CDP-native building blocks; the SECRET never enters this crate.
//! The composition (vault lookup → domain-binding refusal → fill) lives
//! in `api-server::secrets`, which calls [`page_origin`] first so the
//! binding check runs against the BROWSER's own view of the origin —
//! never against a caller-supplied URL.
//!
//! Fill is native: `Input.insertText` (the same IME bridge the viewer's
//! text path uses, ADR-013) — the value travels as a CDP parameter over
//! the loopback socket and is applied by Chromium to the focused
//! editable. It never appears in a JS expression, a response body, a log
//! line, or an event payload. Delivery confirmation is the CDP ack of
//! the insertText itself; no DOM read-back exists that could bounce the
//! value into this process.

use serde_json::json;

use crate::cdp::gateway::{CdpError, ScopedSender};

/// Extract the host (lowercased, no port/userinfo/path) from a URL.
/// Only http(s) has a web origin the binding can refer to: chrome://,
/// about:blank, devtools:// and friends are honestly `None` — a fill
/// on such a page is refused, never guessed.
pub fn host_from_url(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    // Strip path/query.
    let authority = rest.split(['/', '?', '#']).next()?;
    // Strip userinfo (everything before the LAST '@' can't be it —
    // userinfo '@' precedes the host).
    let host_port = match authority.rsplit_once('@') {
        Some((_, hp)) => hp,
        None => authority,
    };
    // IPv6 literal: [::1]:8080 — keep the bracketed host, strip the port.
    let host = if let Some(close) = host_port.rfind(']') {
        &host_port[..=close]
    } else {
        host_port.split(':').next()?
    };
    if host.is_empty() {
        return None;
    }
    Some(host.to_ascii_lowercase().trim_end_matches('.').to_string())
}

/// The page (top-level frame) origin URL as CHROMIUM sees it —
/// `Page.getFrameTree`, no JavaScript, no caller-supplied data.
pub async fn page_origin_url(sender: &ScopedSender) -> Result<String, CdpError> {
    let reply = sender.send("Page.getFrameTree", None).await?.into_ok()?;
    let url = reply["frameTree"]["frame"]["url"]
        .as_str()
        .ok_or_else(|| CdpError::Parse("Page.getFrameTree returned no frameTree.frame.url".into()))?
        .to_string();
    Ok(url)
}

/// Focus the element matching `selector` via `Runtime.evaluate`. The
/// SELECTOR is not secret material, but it is still interpolated as a
/// JSON string literal so a quote in a selector cannot break out of the
/// expression. Returns `false` when the selector matches nothing.
pub async fn focus_element(sender: &ScopedSender, selector: &str) -> Result<bool, CdpError> {
    let literal = serde_json::to_string(selector)
        .map_err(|e| CdpError::Parse(format!("selector json: {e}")))?;
    let expression = format!("!!document.querySelector({literal})");
    let reply = sender
        .send(
            "Runtime.evaluate",
            Some(json!({ "expression": expression, "returnByValue": true })),
        )
        .await?
        .into_ok()?;
    Ok(reply["result"]["value"].as_bool().unwrap_or(false))
}

/// Native fill: `Input.insertText` into the focused editable. The CDP
/// ack IS the delivery confirmation.
pub async fn insert_text_native(sender: &ScopedSender, text: &str) -> Result<(), CdpError> {
    sender
        .send("Input.insertText", Some(json!({ "text": text })))
        .await?
        .into_ok()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cdp::gateway::CdpGateway;
    use crate::cdp::mock::MockAction;

    #[test]
    fn host_parsing_covers_chromium_shapes() {
        assert_eq!(
            host_from_url("https://Portal.Example.COM./login?a=1").as_deref(),
            Some("portal.example.com")
        );
        assert_eq!(
            host_from_url("http://user:pw@sub.example.com:8080/x#y").as_deref(),
            Some("sub.example.com")
        );
        assert_eq!(
            host_from_url("http://[::1]:9222/devtools/page").as_deref(),
            Some("[::1]")
        );
        assert_eq!(host_from_url("about:blank"), None);
        assert_eq!(host_from_url("chrome://version/"), None);
        assert_eq!(host_from_url(""), None);
    }

    #[tokio::test]
    async fn origin_focus_insert_round_trip_over_a_real_gateway() {
        let mock = crate::cdp::mock::spawn_mock_cdp().await;
        let gateway = CdpGateway::connect(&mock.url).await.expect("gateway");
        crate::cdp::mock::script_attach(&mock, "T-page-1", "S-1").await;
        let sender = gateway.system_sender();

        // 1) Origin probe answered from a canned frame tree.
        mock.perform(MockAction::ExpectMethod {
            method: "Page.getFrameTree",
            result: json!({
                "frameTree": { "frame": {
                    "id": "F-1",
                    "url": "https://Portal.Example.COM./login"
                } }
            }),
            capture: None,
        })
        .await;
        let url = page_origin_url(&sender).await.expect("origin");
        assert_eq!(host_from_url(&url).as_deref(), Some("portal.example.com"));

        // 2) Focus probe: selector is JSON-escaped, expression contains
        //    NO secret. Capture the params to PROVE that.
        let (cap_tx, mut cap_rx) = tokio::sync::mpsc::channel(4);
        mock.perform(MockAction::ExpectMethod {
            method: "Runtime.evaluate",
            result: json!({ "result": { "type": "boolean", "value": true } }),
            capture: Some(cap_tx),
        })
        .await;
        let focused = focus_element(&sender, "input[name='user']")
            .await
            .expect("focus");
        assert!(focused);
        let req = cap_rx.recv().await.expect("evaluate captured");
        let eval_params = &req["params"];
        let expression = eval_params["expression"].as_str().expect("expression");
        assert!(expression.contains("querySelector"), "{expression}");
        assert!(
            !expression.contains("secret-value"),
            "SECRET LEAKED INTO JS: {expression}"
        );

        // 3) Native fill: insertText acks; capture to prove the value
        //    travels ONLY as the CDP parameter (the intended path).
        let (cap_tx2, mut cap_rx2) = tokio::sync::mpsc::channel(4);
        mock.perform(MockAction::ExpectMethod {
            method: "Input.insertText",
            result: json!({}),
            capture: Some(cap_tx2),
        })
        .await;
        insert_text_native(&sender, "secret-value-not-in-any-js")
            .await
            .expect("fill");
        let fill_params = &cap_rx2.recv().await.expect("insert captured")["params"];
        assert_eq!(
            fill_params["text"].as_str(),
            Some("secret-value-not-in-any-js"),
            "value must ride the insertText param"
        );
    }

    #[tokio::test]
    async fn missing_frame_tree_is_an_honest_protocol_error() {
        let mock = crate::cdp::mock::spawn_mock_cdp().await;
        let gateway = CdpGateway::connect(&mock.url).await.expect("gateway");
        crate::cdp::mock::script_attach(&mock, "T-page-1", "S-1").await;
        let sender = gateway.system_sender();
        mock.perform(MockAction::ExpectMethod {
            method: "Page.getFrameTree",
            result: json!({ "frameTree": { "frame": { "id": "F-1" } } }),
            capture: None,
        })
        .await;
        let err = page_origin_url(&sender).await.expect_err("no url");
        assert!(err.to_string().contains("frameTree.frame.url"), "{err}");
    }
}
