//! CDP subsystem: wire types, authenticated gateway, scoped capability
//! tokens, and the single screencast multiplexer (PSD §3.3, task M1-04).

pub mod capability;
pub mod challenge;
pub mod checkout;
pub mod fill_broker;
pub mod gateway;
pub mod message;
// The scripted mock CDP is test infrastructure: its own crate's tests
// always have it; cross-crate tests (api-server compose tests) opt in
// via the `test-mock` feature.
#[cfg(any(test, feature = "test-mock"))]
pub mod mock;
pub mod multiplexer;
