//! LBAP v5.0 API server binary: loopback-first listener over the
//! control-plane library (web control plane law, PSD §3.4).
//!
//! M10-06: `LBAP_BIND` (host:port, default `127.0.0.1:8674`) — container
//! deployments bind a non-loopback interface; bare-metal defaults stay
//! loopback-first. `LBAP_API_PORT` keeps its old meaning when no bind is
//! given (port-only override, host stays 127.0.0.1).

use std::net::{SocketAddr, ToSocketAddrs};

#[tokio::main]
async fn main() {
    let bind = std::env::var("LBAP_BIND")
        .ok()
        .filter(|b| !b.trim().is_empty())
        .map(|b| b.trim().to_string());
    let addr: SocketAddr = match &bind {
        Some(raw) => {
            let resolved = raw.to_socket_addrs().ok().and_then(|mut it| it.next());
            match resolved {
                Some(a) => a,
                None => {
                    eprintln!("LBAP_BIND must be host:port, got {raw:?}");
                    std::process::exit(1);
                }
            }
        }
        None => {
            let port: u16 = std::env::var("LBAP_API_PORT")
                .ok()
                .and_then(|p| p.parse().ok())
                .unwrap_or(8_674);
            SocketAddr::from(([127, 0, 0, 1], port))
        }
    };
    match api_server::serve(addr).await {
        Ok(bound) => {
            println!("lbap api-server ready on {bound}");
        }
        Err(e) => {
            eprintln!("api-server failed: {e}");
            std::process::exit(1);
        }
    }
}
