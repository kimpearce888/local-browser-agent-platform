//! LBAP v5.0 policy & security plane. M0 ships the deterministic core of the
//! Split-Plane Egress Proxy: address classification (SSRF/private-network
//! blocking, PSD §3.4) and the default telemetry/feedback deny list. The
//! HTTP proxy engine, split-sandbox controller, and vault grow here in M3.

pub mod egress;
pub mod sandbox;

pub use egress::{AddrClass, HostDenyList, TelemetryDenyList};
pub use sandbox::{
    build_repl_plan, chromium_launch_decision, detect_userns_status, effective_uid,
    ChromiumDecision, ForbiddenSet, Helpers, ReplSandboxPlan, ReplSpec, ReplTier, SandboxMode,
    UsernsStatus,
};
