//! LBAP v5.0 agent runtime pieces that are fully deterministic today:
//! local-LLM provider registry, dynamic context clamping, and the
//! `lbap.ipc.v1` length-prefixed JSON framing shared with the Python worker.
//! The Unix-socket server, worker supervisor, and qualification suite grow
//! here in M1 (tasks M1-05…M1-07).

pub mod clamp;
pub mod ipc;
pub mod providers;

pub use clamp::max_context_chars;
pub use ipc::{FrameDecoder, IpcError, PROTOCOL_NAME};
pub use providers::{default_ports, ProviderKind};
