//! LBAP v5.0 core domain: entities, IDs, state machines, durable event
//! envelope, and the error taxonomy shared by every crate.
//!
//! This crate is intentionally dependency-light and synchronous so it can be
//! used everywhere (storage, browser-runtime, api-server, mcp-cli).

pub mod entities;
pub mod error;
pub mod events;
pub mod ids;
pub mod leases;
pub mod sessions;
pub mod state;

pub use entities::{BrowserLifecycle, Profile, Session};
pub use error::DomainError;
pub use events::{EventEnvelope, EventKind};
pub use ids::LbapId;
pub use leases::{InputLease, ProfileLease, ViewerLease};
pub use sessions::{FileProvenance, MessageMode, MessageStatus, SessionState};
pub use state::RunState;
