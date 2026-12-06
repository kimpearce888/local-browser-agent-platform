//! CDP subsystem: wire types, authenticated gateway, scoped capability
//! tokens, and the single screencast multiplexer (PSD §3.3, task M1-04).

pub mod capability;
pub mod challenge;
pub mod gateway;
pub mod message;
#[cfg(test)]
pub(crate) mod mock;
pub mod multiplexer;
