//! Approval Engine (PSD §3.4 line 46 / M3-04, ADR-037): action-digest
//! bound, double-submit prevention, deterministic policy thresholds.
//!
//! The binding property: an approval is granted for a DIGEST of the
//! canonical form of the action payload — never for a run id, a session
//! id, or a trust-me flag. If ANY salient field (amount, merchant, URL,
//! selector, …) is mutated between grant and consume, the digest
//! differs and the grant is invalid. Canonical form is JSON with
//! recursively sorted object keys and no insignificant whitespace, so
//! semantically equal payloads hash equal regardless of key order.
//!
//! Double-submit prevention is a state machine with a single legal
//! transition into `Consumed`; the storage layer enforces it ATOMICALLY
//! (`UPDATE ... WHERE status = 'granted'` and a rows-affected check),
//! so two concurrent consumers cannot both win.

use serde::Serialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

/// The action classes an agent run can request. Salient fields live in
/// the free-form `payload`; the policy engine extracts what it needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    Navigate,
    FormSubmit,
    Payment,
    Download,
}

impl ActionKind {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "navigate" => Some(Self::Navigate),
            "form_submit" | "form-submit" => Some(Self::FormSubmit),
            "payment" => Some(Self::Payment),
            "download" => Some(Self::Download),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Navigate => "navigate",
            Self::FormSubmit => "form_submit",
            Self::Payment => "payment",
            Self::Download => "download",
        }
    }
}

/// The action an agent wants to perform — the digest covers kind AND
/// payload (a kind swap alone must also invalidate a grant).
#[derive(Debug, Clone)]
pub struct AgentAction {
    pub kind: ActionKind,
    pub payload: Value,
}

impl AgentAction {
    pub fn digest(&self) -> String {
        action_digest(self.kind, &self.payload)
    }
}

/// Canonical JSON: recursively sort object keys, drop nothing, no
/// whitespace. Arrays keep order (semantic). Numbers render via serde
/// (integer/float distinction preserved) — callers must send integers
/// for money in the smallest unit (cents) to avoid float drift.
pub fn canonical_json(value: &Value) -> String {
    fn canon(value: &Value, out: &mut String) {
        match value {
            Value::Object(map) => {
                // Keys sorted; each key/value JSON-escaped like serde.
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                out.push('{');
                for (i, k) in keys.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    // Keys are JSON-escaped exactly like values.
                    out.push_str(&serde_json::to_string(k).expect("key string"));
                    out.push(':');
                    canon(&map[*k], out);
                }
                out.push('}');
            }
            Value::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    canon(item, out);
                }
                out.push(']');
            }
            other => out.push_str(&serde_json::to_string(other).expect("json scalar renders")),
        }
    }
    let mut out = String::new();
    canon(value, &mut out);
    out
}

/// SHA-256 over the canonical form of kind + payload, hex-encoded.
/// The kind is bound as a JSON key so `{"kind":"payment","payload":{...}}`
/// cannot collide with any payload-only object.
pub fn action_digest(kind: ActionKind, payload: &Value) -> String {
    let mut envelope = Map::new();
    envelope.insert("kind".to_string(), Value::String(kind.as_str().to_string()));
    envelope.insert("payload".to_string(), payload.clone());
    let canonical = canonical_json(&Value::Object(envelope));
    let hash = Sha256::digest(canonical.as_bytes());
    let mut hex = String::with_capacity(64);
    for b in hash {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

/// Deterministic policy: which actions run without a human, which need
/// a grant. All checks fail CLOSED — an unknown domain or an absent
/// amount on a payment is a REQUIREMENT, not an auto-pass.
// Derived Default IS the policy default: no threshold, no allow
// list, no always-require kinds — the strict PSD posture.
#[derive(Debug, Clone, Default)]
pub struct ApprovalPolicy {
    /// Payments at or above this many CENTS need approval. `None`
    /// means every payment needs approval (the PSD default).
    pub max_auto_payment_cents: Option<u64>,
    /// Navigation/form-submit/download hosts allowed without approval.
    /// Suffix-anchored: `acme.example` allows `app.acme.example` but
    /// NOT `evilacme.example`. Empty list = every navigation needs
    /// approval.
    pub allow_domains: Vec<String>,
    /// Action kinds that ALWAYS need approval regardless of payload.
    pub always_require: Vec<ActionKind>,
}

/// Dot-anchored suffix match: host == entry or host ends with
/// `.entry`. Lowercased; `entry` may itself carry a subdomain.
pub fn domain_allowed(host: &str, allow: &[String]) -> bool {
    let host = host.to_ascii_lowercase();
    let host = host.trim_end_matches('.').trim_start_matches("www.");
    allow.iter().any(|entry| {
        let entry = entry.to_ascii_lowercase().trim_end_matches('.').to_string();
        host == entry || host.ends_with(&format!(".{entry}"))
    })
}

/// The URL a navigate/form-submit/download targets — extracted from the
/// payload so the digest covers it implicitly AND the domain policy can
/// read it. Absent URL = not allowed (fail closed).
pub fn target_host(payload: &Value) -> Option<String> {
    let url = payload.get("url")?.as_str()?;
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = match authority.rsplit_once('@') {
        Some((_, hp)) => hp,
        None => authority,
    };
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

/// The payment amount in cents (payload key `amount_cents`, integer).
pub fn payment_cents(payload: &Value) -> Option<u64> {
    payload.get("amount_cents").and_then(|v| v.as_u64())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "decision")]
pub enum Decision {
    /// The run may proceed; a grant is NOT needed. The digest is still
    /// recorded for the audit trail.
    Auto,
    /// A human must grant before this exact action (digest) runs.
    RequiresApproval { reasons: Vec<String> },
}

impl ApprovalPolicy {
    pub fn decide(&self, action: &AgentAction) -> Decision {
        let mut reasons: Vec<String> = Vec::new();

        if self.always_require.contains(&action.kind) {
            reasons.push(format!(
                "kind '{}' is always human-approved",
                action.kind.as_str()
            ));
        }

        match action.kind {
            ActionKind::Payment => {
                // M4-04 (ADR-044 §1): a payment must ALSO land on the
                // domain allow list — amount-only gating let an
                // under-threshold charge go to ANY host. Fail closed:
                // an unparseable target needs a human too.
                match target_host(&action.payload) {
                    None => reasons.push(
                        "payment without a parseable https target cannot be auto-approved (fail closed)"
                            .to_string(),
                    ),
                    Some(host) => {
                        if !domain_allowed(&host, &self.allow_domains) {
                            reasons.push(format!(
                                "payment target host '{host}' is not on the allow list"
                            ));
                        }
                    }
                }
                match payment_cents(&action.payload) {
                    None => reasons.push(
                        "payment without an integer 'amount_cents' field cannot be auto-approved (fail closed)"
                            .to_string(),
                    ),
                    Some(cents) => match self.max_auto_payment_cents {
                        None => reasons.push(format!(
                            "payment of {cents} cents exceeds policy: no auto-approved payment threshold configured"
                        )),
                        Some(max) if cents >= max => reasons.push(format!(
                            "payment of {cents} cents is at or above the auto-approval threshold ({max} cents)"
                        )),
                        Some(_) => {}
                    },
                }
            }
            ActionKind::Navigate | ActionKind::FormSubmit | ActionKind::Download => {
                match target_host(&action.payload) {
                    None => reasons.push(
                        "no parseable http(s) target URL in payload (fail closed)".to_string(),
                    ),
                    Some(host) => {
                        if !domain_allowed(&host, &self.allow_domains) {
                            reasons.push(format!("target host '{host}' is not on the allow list"));
                        }
                    }
                }
            }
        }

        if reasons.is_empty() {
            Decision::Auto
        } else {
            Decision::RequiresApproval { reasons }
        }
    }
}

/// Lifecycle of an approval row (mirrors the storage `status` column).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalStatus {
    Pending,
    Granted,
    Denied,
    Consumed,
}

impl ApprovalStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Granted => "granted",
            Self::Denied => "denied",
            Self::Consumed => "consumed",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "pending" => Some(Self::Pending),
            "granted" => Some(Self::Granted),
            "denied" => Some(Self::Denied),
            "consumed" => Some(Self::Consumed),
            _ => None,
        }
    }
}

/// Pure consume-side verification: given a stored grant's digest/status
/// and the digest of the payload the run SUBMITS at consume time, decide
/// whether the action may proceed. The storage layer still owns the
/// atomic status transition; this is the check that makes tampering
/// useless even before the write.
pub fn verify_consume(
    stored_digest: &str,
    stored_status: &str,
    submitted_digest: &str,
) -> Result<(), ConsumeError> {
    match ApprovalStatus::parse(stored_status) {
        Some(ApprovalStatus::Granted) => {}
        Some(ApprovalStatus::Consumed) => {
            return Err(ConsumeError::AlreadyConsumed);
        }
        Some(ApprovalStatus::Denied) => return Err(ConsumeError::Denied),
        Some(ApprovalStatus::Pending) | None => {
            return Err(ConsumeError::NotGranted);
        }
    }
    if stored_digest != submitted_digest {
        return Err(ConsumeError::DigestMismatch);
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum ConsumeError {
    #[error("approval was already consumed (double-submit refused)")]
    AlreadyConsumed,
    #[error("approval was denied by the human")]
    Denied,
    #[error("approval is pending or unknown — never granted")]
    NotGranted,
    #[error("action digest mismatch: the payload changed since the grant (amount/merchant/URL mutation)")]
    DigestMismatch,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn action(kind: ActionKind, payload: Value) -> AgentAction {
        AgentAction { kind, payload }
    }

    #[test]
    fn canonical_form_is_order_insensitive() {
        let a = json!({"merchant": "ACME", "amount_cents": 1999, "nested": {"b": 1, "a": 2}});
        let b = json!({"amount_cents": 1999, "nested": {"a": 2, "b": 1}, "merchant": "ACME"});
        assert_eq!(canonical_json(&a), canonical_json(&b));
        // Arrays keep order (semantic).
        let c = json!({"xs": [1, 2, 3]});
        let d = json!({"xs": [3, 2, 1]});
        assert_ne!(canonical_json(&c), canonical_json(&d));
    }

    #[test]
    fn digest_binds_kind_and_every_salient_field() {
        let base = action(
            ActionKind::Payment,
            json!({"merchant": "ACME Store", "amount_cents": 1999, "url": "https://pay.acme.example/checkout"}),
        );
        let base_digest = base.digest();

        // Amount mutated → grant invalid.
        let mut a2 = base.clone();
        a2.payload["amount_cents"] = json!(2999);
        assert_ne!(
            a2.digest(),
            base_digest,
            "amount mutation must change digest"
        );

        // Merchant mutated → grant invalid.
        let mut a3 = base.clone();
        a3.payload["merchant"] = json!("ACME Store Ltd");
        assert_ne!(
            a3.digest(),
            base_digest,
            "merchant mutation must change digest"
        );

        // URL mutated → grant invalid.
        let mut a4 = base.clone();
        a4.payload["url"] = json!("https://evil.example/checkout");
        assert_ne!(a4.digest(), base_digest, "URL mutation must change digest");

        // Kind swapped → grant invalid (kind is inside the envelope).
        let a5 = AgentAction {
            kind: ActionKind::FormSubmit,
            payload: base.payload.clone(),
        };
        assert_ne!(a5.digest(), base_digest, "kind swap must change digest");

        // Semantic-equal re-render (key order) → same digest.
        let a6 = action(
            ActionKind::Payment,
            json!({"url": "https://pay.acme.example/checkout", "amount_cents": 1999, "merchant": "ACME Store"}),
        );
        assert_eq!(a6.digest(), base_digest);
    }

    #[test]
    fn payment_thresholds_fail_closed() {
        // M4-04 (ADR-044 §1): payments ALSO need the target host on
        // the allow list — an under-threshold charge to ANY host is no
        // longer auto-approved. Auto now requires BOTH conditions.
        let policy = ApprovalPolicy {
            max_auto_payment_cents: Some(5000),
            allow_domains: vec!["acme.example".to_string()],
            ..Default::default()
        };
        let on_domain = json!({"url": "https://pay.acme.example/checkout", "amount_cents": 4999});
        // Below threshold AND on-domain → auto.
        let d = policy.decide(&action(ActionKind::Payment, on_domain.clone()));
        assert_eq!(d, Decision::Auto);
        // Below threshold but OFF-domain → approval.
        let off_domain = json!({"url": "https://evil.example.net/checkout", "amount_cents": 4999});
        let d = policy.decide(&action(ActionKind::Payment, off_domain));
        assert!(matches!(d, Decision::RequiresApproval { .. }));
        // At threshold → approval.
        let d = policy.decide(&action(
            ActionKind::Payment,
            json!({"url": "https://pay.acme.example/checkout", "amount_cents": 5000}),
        ));
        assert!(matches!(d, Decision::RequiresApproval { .. }));
        // Missing amount → approval (fail closed), never a panic.
        let d = policy.decide(&action(ActionKind::Payment, json!({"merchant": "ACME"})));
        assert!(matches!(d, Decision::RequiresApproval { .. }));
        // No threshold configured → every payment needs approval.
        let strict = ApprovalPolicy::default();
        let d = strict.decide(&action(ActionKind::Payment, on_domain));
        assert!(matches!(d, Decision::RequiresApproval { .. }));
    }

    #[test]
    fn domain_allow_list_is_suffix_anchored_and_fails_closed() {
        let policy = ApprovalPolicy {
            allow_domains: vec!["acme.example".to_string()],
            ..Default::default()
        };
        for url in [
            "https://acme.example/x",
            "https://app.acme.example/deep/path?q=1",
            "https://ACME.EXAMPLE./UPPER",
        ] {
            let d = policy.decide(&action(ActionKind::Navigate, json!({"url": url})));
            assert_eq!(d, Decision::Auto, "{url}");
        }
        for url in [
            "https://evilacme.example/x",         // prefix fake
            "https://acme.example.evil.tld",      // suffix fake
            "https://evil.example/acme.example",  // host vs path confusion
            "ftp://acme.example/file",            // non-web scheme
            "about:blank",                        // no URL at all
            "https://acme.example@evil.example/", // userinfo trick
        ] {
            let d = policy.decide(&action(ActionKind::Navigate, json!({"url": url})));
            assert!(matches!(d, Decision::RequiresApproval { .. }), "{url}");
        }
        // Always-require kinds fire even on allowed domains.
        let policy = ApprovalPolicy {
            allow_domains: vec!["acme.example".to_string()],
            always_require: vec![ActionKind::Download],
            ..Default::default()
        };
        let d = policy.decide(&action(
            ActionKind::Download,
            json!({"url": "https://acme.example/drop.zip"}),
        ));
        assert!(matches!(d, Decision::RequiresApproval { .. }));
    }

    #[test]
    fn consume_verification_rejects_tamper_replay_and_nongrants() {
        let granted_digest = action(ActionKind::Payment, json!({"amount_cents": 1999})).digest();
        // Correct digest + granted → ok.
        assert!(verify_consume(&granted_digest, "granted", &granted_digest).is_ok());
        // Tampered payload.
        let tampered = action(ActionKind::Payment, json!({"amount_cents": 2999})).digest();
        assert!(matches!(
            verify_consume(&granted_digest, "granted", &tampered),
            Err(ConsumeError::DigestMismatch)
        ));
        // Replay after consumption.
        assert!(matches!(
            verify_consume(&granted_digest, "consumed", &granted_digest),
            Err(ConsumeError::AlreadyConsumed)
        ));
        // Denied / pending / unknown status.
        assert!(matches!(
            verify_consume(&granted_digest, "denied", &granted_digest),
            Err(ConsumeError::Denied)
        ));
        assert!(matches!(
            verify_consume(&granted_digest, "pending", &granted_digest),
            Err(ConsumeError::NotGranted)
        ));
        assert!(matches!(
            verify_consume(&granted_digest, "bogus", &granted_digest),
            Err(ConsumeError::NotGranted)
        ));
    }
}
