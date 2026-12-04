//! LBAP v5.0 policy & security plane. M0 ships the deterministic core of the
//! Split-Plane Egress Proxy: address classification (SSRF/private-network
//! blocking, PSD §3.4) and the default telemetry/feedback deny list. The
//! HTTP proxy engine, split-sandbox controller, and vault grow here in M3.

pub mod egress;

pub use egress::{AddrClass, HostDenyList, TelemetryDenyList};
