//! LBAP v5.0 agent runtime pieces: local-LLM provider registry, dynamic
//! context clamping, the `lbap.ipc.v1` length-prefixed JSON framing shared
//! with the Python worker, and (M1-05) the authenticated session Unix-socket
//! server with its durable storage handler. The worker supervisor and
//! qualification suite grow here in M1 (tasks M1-06…M1-07).

pub mod clamp;
pub mod discovery;
pub mod ipc;
// M12-01 dual transport: UDS on Unix, ephemeral loopback TCP + endpoint
// file on Windows — platform branches are gated INSIDE the modules.
pub mod ipc_server;
pub mod providers;
pub mod session_handler;
pub mod slot_scheduler;

pub use clamp::max_context_chars;
pub use discovery::{
    default_dialect, discover, resolve_spec, validate_loopback_url, Dialect, DiscoveredModel,
    DiscoveryError, ResolvedModelSpec,
};
pub use ipc::{FrameDecoder, IpcError, PROTOCOL_NAME};
pub use ipc_server::{IpcServerError, ServedOutcome, SessionHandler, SessionIpcServer};
pub use providers::{default_ports, ProviderKind};
pub use session_handler::{set_event_hook, PinnedRunHandler, StorageSessionHandler};
