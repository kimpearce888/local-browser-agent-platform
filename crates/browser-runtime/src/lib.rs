//! LBAP v5.0 browser runtime. Rust owns every Chromium process tree and all
//! CDP traffic (ADR-002/ADR-003); this crate grows the supervisor, gateway,
//! and multiplexer in M1. M0 ships the profile snapshot primitives that have
//! no host dependencies: deterministic cache stripping.

pub mod profile;

pub use profile::{strip_profile_caches, CACHE_STRIP_DIRS};
