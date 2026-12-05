//! Cross-language integration demo: binds an authenticated session socket
//! (0600 token file + SO_PEERCRED) with the durable storage handler over an
//! in-memory DB, then serves worker connections until one says `shutdown`.
//!
//! ```text
//! cargo run -p agent-runtime --example ipc_session_demo /tmp/session-dir
//! # → prints "READY <socket_path>" then serves; the Python client in
//! # scripts/cross_language_client.py drives a full run lifecycle.
//! ```

use std::sync::Arc;

use agent_runtime::{ServedOutcome, SessionIpcServer, StorageSessionHandler};
use core_domain::LbapId;
use storage::engine::Db;

#[tokio::main]
async fn main() -> Result<(), String> {
    let session_dir = std::env::args()
        .nth(1)
        .ok_or("usage: ipc_session_demo <session-dir>")?;
    let db = Arc::new(Db::open_in_memory().map_err(|e| e.to_string())?);
    let server =
        SessionIpcServer::bind(std::path::Path::new(&session_dir)).map_err(|e| e.to_string())?;
    let mut handler = StorageSessionHandler::new(db, LbapId::generate(), LbapId::generate());

    println!("READY {}", server.socket_path().display());
    use std::io::Write as _;
    std::io::stdout().flush().map_err(|e| e.to_string())?;

    loop {
        match server
            .serve_one(&mut handler)
            .await
            .map_err(|e| e.to_string())?
        {
            ServedOutcome::Shutdown => {
                println!("SERVED shutdown");
                break;
            }
            ServedOutcome::ClientClosed => {
                println!("SERVED client_closed");
            }
        }
    }
    Ok(())
}
