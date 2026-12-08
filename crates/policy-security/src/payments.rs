//! Payment provider adapters (M4-04, ADR-044 §1): the Stripe Link
//! wallet wire adapter and its bridge into the M3-04 approval engine.
//!
//! ZERO RAW PAN/CVV — enforced at the type level: NO struct in this
//! module has a field for card numbers or CVC values. Requests are
//! built from non-sensitive identifiers only (email, session id,
//! amount-cents, currency, host). The wire contract follows the
//! CONFIRMED Stripe conventions (form-encoded POST to
//! `/v1/checkout/sessions`; the `wallet_options` parameter exists per
//! the basil 2025-04-30 changelog). Field-level response parsing is
//! the adapter's OWN contract, proven against a real local server in
//! tests; live-stripe fidelity needs customer credentials from the
//! vault (ADR-033) and is an explicit non-goal here.

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PaymentError {
    #[error("transport: {0}")]
    Transport(String),
    #[error("provider returned status {0}")]
    ProviderStatus(u16),
    #[error("response missing required field {0:?}")]
    MissingField(&'static str),
    #[error("amount overflow or invalid currency")]
    InvalidAmount,
}

impl From<reqwest::Error> for PaymentError {
    fn from(e: reqwest::Error) -> Self {
        PaymentError::Transport(e.to_string())
    }
}

/// What the adapter knows about a wallet — identifiers ONLY (ADR-044
/// §1: no PAN/CVV field can exist on payment types).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WalletStatus {
    /// Provider session id (e.g. Stripe `cs_...`).
    pub session_id: String,
    /// `link` is available as a payment method for this session.
    pub link_available: bool,
    pub currency: String,
    /// Integer cents — the approval engine's native unit.
    pub amount_cents: u64,
}

/// A checkout the agent WANTS to perform. This struct is what the
/// approval engine digests (canonical JSON → SHA-256); it holds zero
/// credential material by construction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckoutIntent {
    pub host: String,
    pub amount_cents: u64,
    pub currency: String,
    /// Provider session id binding the intent to a wallet status.
    pub session_id: String,
}

impl CheckoutIntent {
    /// The approval-engine payload: the SAME shape approvals.rs
    /// parses (`url` + `amount_cents`), so `action_digest` covers
    /// host and amount together.
    pub fn approval_payload(&self) -> serde_json::Value {
        serde_json::json!({
            "url": format!("https://{}", self.host),
            "amount_cents": self.amount_cents,
            "currency": self.currency,
            "session_id": self.session_id,
        })
    }
}

/// Stripe Link wire client. `base_url` is configurable so tests run
/// against a REAL local server speaking the adapter contract and
/// production points at `https://api.stripe.com`.
pub struct StripeLinkClient {
    base_url: String,
    /// Secret key — supplied by the caller from the secrets vault at
    /// runtime; NEVER embedded in code or tests-as-facts.
    secret_key: Option<String>,
}

impl StripeLinkClient {
    pub fn new(base_url: &str) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            secret_key: None,
        }
    }

    pub fn with_secret_key(mut self, key: &str) -> Self {
        self.secret_key = Some(key.to_string());
        self
    }

    fn client(&self) -> reqwest::blocking::Client {
        reqwest::blocking::Client::new()
    }

    fn auth_header(&self) -> Option<(String, String)> {
        self.secret_key
            .as_ref()
            .map(|k| ("Authorization".to_string(), format!("Bearer {k}")))
    }

    /// Create a Checkout Session for the given intent and read back
    /// the wallet status. Wire: form-encoded `POST /v1/checkout/sessions`
    /// with `wallet_options[link]=auto` (the basil changelog
    /// parameter) + the intent metadata; the adapter contract reads
    /// `id`, `object`, and `status` from the response.
    pub fn create_wallet_session(
        &self,
        intent: &CheckoutIntent,
    ) -> Result<WalletStatus, PaymentError> {
        let body = [
            ("wallet_options[link]", "auto".to_string()),
            ("mode", "payment".to_string()),
            (
                "line_items[0][price_data][currency]",
                intent.currency.clone(),
            ),
            (
                "line_items[0][price_data][unit_amount]",
                intent.amount_cents.to_string(),
            ),
            ("line_items[0][quantity]", "1".to_string()),
            ("metadata[session_binding]", intent.session_id.clone()),
        ]
        .map(|(k, v)| format!("{}={}", form_encode(k), form_encode(&v)))
        .join("&");

        let mut req = self
            .client()
            .post(format!("{}/v1/checkout/sessions", self.base_url))
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body);
        if let Some(h) = self.auth_header() {
            req = req.header(h.0, h.1);
        }
        let resp = req.send()?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(PaymentError::ProviderStatus(status));
        }
        let payload: serde_json::Value = resp.json()?;
        let session_id = payload
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or(PaymentError::MissingField("id"))?
            .to_string();
        let object = payload
            .get("object")
            .and_then(|v| v.as_str())
            .ok_or(PaymentError::MissingField("object"))?;
        if object != "checkout.session" {
            return Err(PaymentError::MissingField("object=checkout.session"));
        }
        // The adapter contract: wallet availability is surfaced in the
        // session's `wallet_options` echo — `link: "available"` when
        // Link can be offered.
        let link_available = payload
            .get("wallet_options")
            .and_then(|w| w.get("link"))
            .and_then(|l| l.as_str())
            .map(|s| s == "available")
            .unwrap_or(false);
        let currency = payload
            .get("currency")
            .and_then(|v| v.as_str())
            .ok_or(PaymentError::MissingField("currency"))?
            .to_string();
        let amount_cents = payload
            .get("amount_total")
            .and_then(|v| v.as_u64())
            .ok_or(PaymentError::MissingField("amount_total"))?;
        if amount_cents != intent.amount_cents {
            return Err(PaymentError::InvalidAmount);
        }
        Ok(WalletStatus {
            session_id,
            link_available,
            currency,
            amount_cents,
        })
    }
}

fn form_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

// ---------- approval bridge (ADR-044 §1) ----------

use crate::approvals::{action_digest, ActionKind, AgentAction, ApprovalPolicy, Decision};

/// Bridge: intent → approval-engine action. The digest binds host,
/// amount, currency, and session id — change ANY of them and the
/// stored grant no longer matches (tamper-evidence carried over from
/// ADR-037).
pub fn payment_action(intent: &CheckoutIntent) -> AgentAction {
    AgentAction {
        kind: ActionKind::Payment,
        payload: intent.approval_payload(),
    }
}

/// Full gate: policy decision for a wallet checkout. `Some(true)` =
/// auto-approve; `Some(false)` = needs human approval (digest-bound);
/// `Err` = the policy refuses outright per M3-04 semantics.
pub fn gate_checkout(policy: &ApprovalPolicy, intent: &CheckoutIntent) -> Decision {
    policy.decide(&payment_action(intent))
}

/// The digest a human approval must bind to — callers store THIS and
/// later compare against the payload at execution time.
pub fn checkout_digest(intent: &CheckoutIntent) -> String {
    action_digest(ActionKind::Payment, &intent.approval_payload())
}
