//! Scoped capability tokens for the authenticated CDP Gateway (PSD §3.3,
//! TODO M1-04 "scoped capability tokens, token redaction", ADR-014).
//!
//! Threat model: consumers of the gateway (Live Viewer, agent runtime,
//! recorder, future observer leases) must never get more CDP surface than
//! their role needs, and the token string itself must never leak into logs,
//! events, or forwarded params.

use std::fmt;

/// Who is speaking to the gateway.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Scope {
    /// In-process platform components (multiplexer, recorder, HAR
    /// collector). Broadest access; never issued over the wire.
    System,
    /// The agent driving the browser under the exclusive control lease.
    Agent,
    /// A human Live Viewer session — read-only by construction.
    Viewer,
}

/// Methods the multiplexer exclusively owns (single `Page.startScreencast`
/// per browser, PSD §3.3); no other scope may send them.
pub const MULTIPLEXER_OWNED_METHODS: &[&str] = &[
    "Page.startScreencast",
    "Page.screencastFrameAck",
    "Page.stopScreencast",
];

/// Deny-by-default method policy per scope.
///
/// - `System`: everything.
/// - `Agent`: everything EXCEPT the multiplexer-owned screencast methods.
/// - `Viewer`: allowlist ONLY `Input.insertText` (PSD: read-only human
///   viewer; clipboard/IME bridged via `Input.insertText`).
pub fn allows(scope: Scope, method: &str) -> bool {
    match scope {
        Scope::System => true,
        Scope::Agent => !MULTIPLEXER_OWNED_METHODS.contains(&method),
        Scope::Viewer => method == "Input.insertText",
    }
}

/// An opaque bearer token handed to a consumer, bound to one `Scope`.
///
/// The secret never implements `Display`, and `Debug`/`Serialize` show only
/// the scope — the raw string is reachable solely through `secret()`, which
/// the API server (M4) uses for transport to the rightful holder.
pub struct CapabilityToken {
    secret: String,
    scope: Scope,
    /// Monotonic registry id (safe to log/serialize).
    pub id: u64,
}

impl CapabilityToken {
    /// 128 bits of OS randomness, hex-encoded (32 chars).
    fn generate() -> String {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).expect("OS RNG must never fail");
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    pub(crate) fn new(scope: Scope, id: u64) -> Self {
        Self {
            secret: Self::generate(),
            scope,
            id,
        }
    }

    /// The bearer secret. Handled only by the transport layer that delivers
    /// it to the rightful consumer.
    #[must_use]
    pub fn secret(&self) -> &str {
        &self.secret
    }

    #[must_use]
    pub const fn scope(&self) -> Scope {
        self.scope
    }
}

impl fmt::Debug for CapabilityToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CapabilityToken")
            .field("id", &self.id)
            .field("scope", &self.scope)
            .field("secret", &"[REDACTED]")
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewer_is_read_only_with_insert_text_bridge() {
        assert!(allows(Scope::Viewer, "Input.insertText"));
        assert!(!allows(Scope::Viewer, "Runtime.evaluate"));
        assert!(!allows(Scope::Viewer, "Page.navigate"));
        assert!(!allows(Scope::Viewer, "Page.startScreencast"));
        assert!(!allows(Scope::Viewer, "Input.dispatchMouseEvent"));
    }

    #[test]
    fn agent_cannot_touch_multiplexer_owned_screencast() {
        assert!(allows(Scope::Agent, "Page.navigate"));
        assert!(allows(Scope::Agent, "Runtime.evaluate"));
        assert!(allows(Scope::Agent, "Input.dispatchKeyEvent"));
        for method in MULTIPLEXER_OWNED_METHODS {
            assert!(!allows(Scope::Agent, method), "{method} must be denied");
        }
    }

    #[test]
    fn system_scope_is_unrestricted() {
        assert!(allows(Scope::System, "Page.startScreencast"));
        assert!(allows(Scope::System, "Browser.close"));
    }

    #[test]
    fn token_secret_never_leaks_via_debug_or_display() {
        let token = CapabilityToken::new(Scope::Viewer, 1);
        let debug = format!("{token:?}");
        assert!(
            !debug.contains(token.secret()),
            "Debug leaked the secret: {debug}"
        );
        assert!(debug.contains("[REDACTED]"));
        // Display is not implemented at all — compile-time proof of intent.
        // (If someone adds it, this test reminds them to redact.)
        let scope_str = format!("{:?}", token.scope());
        assert_eq!(scope_str, "Viewer");
    }

    #[test]
    fn tokens_are_unique_and_bound_to_their_scope() {
        let a = CapabilityToken::new(Scope::Agent, 1);
        let b = CapabilityToken::new(Scope::Agent, 2);
        assert_ne!(a.secret(), b.secret());
        assert_eq!(a.secret().len(), 32);
        assert_eq!(a.scope(), Scope::Agent);
    }
}
