//! Agentcard checkout interception over the scoped secondary observer
//! (M4-04, ADR-044 §2): the interceptor consumes CDP network events
//! through the observer scope, matches checkout URLs, extracts order
//! metadata, and gates continuation on the M3-04 approval engine.
//! INTERCEPTION WITHOUT CONTROL — the observer sends no CDP method,
//! holds no input rights, and pauses exactly one request pending a
//! policy decision (fail closed).

use serde_json::Value;

use crate::control_lease::{ControlLeaseError, ObserverScope};

use policy_security::approvals::{target_host, ActionKind, AgentAction, ApprovalPolicy, Decision};

/// What the interceptor decided about one observed event.
#[derive(Debug, Clone, PartialEq)]
pub enum Interception {
    /// Not a checkout event (or not in scope): nothing to gate.
    Pass,
    /// A checkout request was observed; `decision` is the approval
    /// engine's verdict for THIS exact payload. The caller may
    /// `Fetch.continueRequest` ONLY on `Decision::Auto`.
    GateCheckout {
        url: String,
        host: String,
        decision: Decision,
    },
}

pub struct CheckoutInterceptor {
    scope: ObserverScope,
    /// Suffix-anchored URL markers that identify checkout traffic
    /// (e.g. "checkout", "payment", "/pay/"). Matched case-insensitively
    /// against the request URL path/query.
    patterns: Vec<String>,
    policy: ApprovalPolicy,
}

impl CheckoutInterceptor {
    pub fn new(scope: ObserverScope, patterns: Vec<String>, policy: ApprovalPolicy) -> Self {
        Self {
            scope,
            patterns,
            policy,
        }
    }

    /// The scope this interceptor is bound to — the wiring attaches
    /// the SAME scope to the lease so capability and interception
    /// agree.
    pub fn scope(&self) -> &ObserverScope {
        &self.scope
    }

    /// Observe ONE raw CDP event. Scope is enforced HERE as well as at
    /// the subscription boundary: an event outside the allow-list is a
    /// typed error, never silently inspected (defense in depth).
    ///
    /// # Errors
    /// `EventOutOfScope` when the event method is not in the scope.
    pub fn observe(&self, event: &Value) -> Result<Interception, ControlLeaseError> {
        let method = event
            .get("method")
            .and_then(Value::as_str)
            .ok_or_else(|| ControlLeaseError::EventOutOfScope("<missing method>".into()))?;
        if !self.scope.allows_event(method) {
            return Err(ControlLeaseError::EventOutOfScope(method.to_string()));
        }
        let url = event
            .pointer("/params/request/url")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !self.is_checkout_url(url) {
            return Ok(Interception::Pass);
        }
        let Some(host) = target_host(&serde_json::json!({ "url": url })) else {
            // Fail closed: an unparseable checkout target needs a human.
            return Ok(Interception::GateCheckout {
                url: url.to_string(),
                host: String::new(),
                decision: Decision::RequiresApproval {
                    reasons: vec!["no parseable https target".to_string()],
                },
            });
        };
        // The Agentcard contract: order metadata rides in the request
        // postData as JSON with `amount_cents`. Absent amount = the
        // approval engine's fail-closed path (missing integer field).
        let mut payload = serde_json::json!({ "url": url });
        if let Some(amount) = event
            .pointer("/params/request/postData")
            .and_then(Value::as_str)
            .and_then(|body| serde_json::from_str::<Value>(body).ok())
            .and_then(|body| body.get("amount_cents").cloned())
        {
            payload["amount_cents"] = amount;
        }
        let decision = self.policy.decide(&AgentAction {
            kind: ActionKind::Payment,
            payload,
        });
        Ok(Interception::GateCheckout {
            url: url.to_string(),
            host,
            decision,
        })
    }

    fn is_checkout_url(&self, url: &str) -> bool {
        let lower = url.to_ascii_lowercase();
        self.patterns
            .iter()
            .any(|p| lower.contains(&p.to_ascii_lowercase()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn interceptor() -> CheckoutInterceptor {
        CheckoutInterceptor::new(
            ObserverScope::checkout_interception(),
            vec!["checkout".to_string(), "/pay".to_string()],
            ApprovalPolicy {
                max_auto_payment_cents: Some(2_000),
                allow_domains: vec!["shop.example".to_string()],
                always_require: vec![],
            },
        )
    }

    fn event(method: &str, url: &str, post_data: Option<&str>) -> Value {
        let mut request = json!({ "url": url });
        if let Some(body) = post_data {
            request["postData"] = json!(body);
        }
        json!({ "method": method, "params": { "request": request } })
    }

    #[test]
    fn scope_is_enforced_at_the_boundary() {
        let ic = interceptor();
        // The three checkout events pass the gate; ANYTHING else —
        // including input and screencast — is a typed refusal.
        for (method, ok) in [
            ("Fetch.requestPaused", true),
            ("Network.requestWillBeSent", true),
            ("Network.responseReceived", true),
            ("Input.dispatchMouseEvent", false),
            ("Page.captureScreenshot", false),
            ("Runtime.evaluate", false),
        ] {
            let res = ic.observe(&event(method, "https://shop.example/x", None));
            match ok {
                true => assert!(res.is_ok(), "{method} must be in scope: {res:?}"),
                false => assert!(
                    matches!(res, Err(ControlLeaseError::EventOutOfScope(ref m)) if m == method),
                    "{method} must be refused: {res:?}"
                ),
            }
        }
    }

    #[test]
    fn checkout_urls_gate_through_the_approval_engine() {
        let ic = interceptor();
        // Under threshold on the allowed domain → Auto.
        let auto = ic
            .observe(&event(
                "Network.requestWillBeSent",
                "https://shop.example/checkout?sku=42",
                Some(r#"{"amount_cents": 1500}"#),
            ))
            .expect("in scope");
        assert_eq!(
            auto,
            Interception::GateCheckout {
                url: "https://shop.example/checkout?sku=42".into(),
                host: "shop.example".into(),
                decision: Decision::Auto,
            }
        );
        // Over threshold → RequiresApproval (the exact payload digest
        // binds host+amount — the approval must be granted against IT).
        let gated = ic
            .observe(&event(
                "Fetch.requestPaused",
                "https://shop.example/checkout",
                Some(r#"{"amount_cents": 999_999}"#),
            ))
            .expect("in scope");
        let Interception::GateCheckout { decision, .. } = gated else {
            panic!("expected a gate");
        };
        assert!(matches!(decision, Decision::RequiresApproval { .. }));

        // Off-domain checkout → RequiresApproval even under threshold
        // (the M4-04 dual gate: domain + amount).
        let off = ic
            .observe(&event(
                "Network.requestWillBeSent",
                "https://other.example/checkout",
                Some(r#"{"amount_cents": 10}"#),
            ))
            .expect("in scope");
        assert!(matches!(
            off,
            Interception::GateCheckout {
                decision: Decision::RequiresApproval { .. },
                ..
            }
        ));

        // Missing amount → fail closed approval, never auto.
        let no_amount = ic
            .observe(&event(
                "Network.requestWillBeSent",
                "https://shop.example/checkout",
                None,
            ))
            .expect("in scope");
        assert!(matches!(
            no_amount,
            Interception::GateCheckout {
                decision: Decision::RequiresApproval { .. },
                ..
            }
        ));

        // Non-checkout URL → Pass (no gate, no error).
        let pass = ic
            .observe(&event(
                "Network.requestWillBeSent",
                "https://shop.example/products",
                None,
            ))
            .expect("in scope");
        assert_eq!(pass, Interception::Pass);
    }

    #[test]
    fn observer_capability_sends_nothing() {
        // Read-only by construction: the capability layer refuses EVERY
        // method for SecondaryObserver.
        for method in [
            "Input.dispatchMouseEvent",
            "Input.insertText",
            "Fetch.continueRequest",
            "Page.captureScreenshot",
            "Runtime.evaluate",
        ] {
            assert!(
                !crate::cdp::capability::allows(
                    crate::cdp::capability::Scope::SecondaryObserver,
                    method
                ),
                "observer must not send {method}"
            );
        }
    }
}
