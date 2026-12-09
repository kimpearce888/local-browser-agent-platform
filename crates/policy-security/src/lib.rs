//! LBAP v5.0 policy & security plane. M0 ships the deterministic core of the
//! Split-Plane Egress Proxy: address classification (SSRF/private-network
//! blocking, PSD §3.4) and the default telemetry/feedback deny list. The
//! HTTP proxy engine, split-sandbox controller, and vault grow here in M3.

pub mod approvals;
pub mod chain;
pub use chain::{spawn_chain_proxy, ChainProxyHandle, ChainStats, Upstream};
pub mod egress;
pub mod gateway;
pub mod netd;
pub mod payments;
pub mod sandbox;
pub mod stealth;
pub mod tls_relay;

pub use approvals::{
    action_digest, canonical_json, domain_allowed, payment_cents, target_host, verify_consume,
    ActionKind, AgentAction, ApprovalPolicy, ApprovalStatus, ConsumeError, Decision,
};
pub use egress::{AddrClass, HostDenyList, TelemetryDenyList};
pub use gateway::{
    default_inference_routes, gate_ip, gate_request, loopback_host_port, resolve_validated,
    spawn_egress_proxy, EgressProxyHandle, GateDecision, LlmRoute, SessionNetPolicy,
};
pub use payments::{gate_checkout, payment_action, StripeLinkClient};
pub use sandbox::{
    build_repl_plan, chromium_launch_decision, detect_userns_status, effective_uid,
    ChromiumDecision, ForbiddenSet, Helpers, ReplSandboxPlan, ReplSpec, ReplTier, SandboxMode,
    UsernsStatus,
};
