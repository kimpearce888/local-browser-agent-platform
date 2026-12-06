//! LBAP v5.0 API server binary: loopback-only listener over the
//! control-plane library (web control plane law, PSD §3.4).

use std::net::SocketAddr;

#[tokio::main]
async fn main() {
    let port: u16 = std::env::var("LBAP_API_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8_674);
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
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
