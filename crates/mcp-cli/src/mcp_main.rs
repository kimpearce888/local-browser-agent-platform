//! LBAP v5.0 Dual-Era MCP server binary (`mcp-cli`, M2-08b, ADR-032).
//!
//! Two transports over the same handler:
//! - `--stdio` (default): legacy handshake over stdio — the local MCP
//!   client process. No auth needed (same-user, loopback-equivalent).
//! - `--http <addr>`: Streamable HTTP under `/mcp`, loopback-only bind,
//!   authenticated with a bearer token (`--token` / `LBAP_MCP_TOKEN`;
//!   required — PSD FR-18 "authenticated Streamable HTTP").

use clap::Parser;
use rmcp::ServiceExt;

#[derive(Debug, Parser)]
#[command(
    name = "mcp-cli",
    version,
    about = "LBAP dual-era MCP server (2026-07-28 stateless + 2025-11-25 legacy)"
)]
pub struct Args {
    /// Serve the legacy handshake over stdio (default when not --http).
    #[arg(long, conflicts_with = "http")]
    pub stdio: bool,

    /// Serve Streamable HTTP on this loopback address (e.g. 127.0.0.1:8675).
    #[arg(long)]
    pub http: Option<std::net::SocketAddr>,

    /// Control-plane base URL (same default as the lbap CLI).
    #[arg(long, env = "LBAP_BASE_URL", default_value = "http://127.0.0.1:8674")]
    pub base_url: String,

    /// Bearer token for HTTP mode (required there; stdio ignores it).
    #[arg(long, env = "LBAP_MCP_TOKEN")]
    pub token: Option<String>,
}

fn main() {
    let args = Args::parse();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let exit = runtime.block_on(async move {
        match args.http {
            None => serve_stdio(&args.base_url).await,
            Some(addr) => serve_http(addr, &args.base_url, args.token.as_deref()).await,
        }
    });
    std::process::exit(exit);
}

async fn serve_stdio(base_url: &str) -> i32 {
    let server = mcp_cli::mcp::LbapMcpServer::new(base_url);
    let (input, output) = rmcp::transport::io::stdio();
    match server.serve((input, output)).await {
        Ok(running) => {
            let _ = running.waiting().await;
            0
        }
        Err(e) => {
            eprintln!("mcp-cli stdio failed: {e}");
            1
        }
    }
}

async fn serve_http(addr: std::net::SocketAddr, base_url: &str, token: Option<&str>) -> i32 {
    // Loopback-only law (PSD §3.4): refuse to expose MCP beyond loopback.
    if !addr.ip().is_loopback() {
        eprintln!("mcp-cli refuses to bind non-loopback {addr} (loopback-only law)");
        return 1;
    }
    // Authenticated Streamable HTTP (PSD FR-18): a token is required.
    let Some(token) = token.filter(|t| !t.trim().is_empty()) else {
        eprintln!("mcp-cli --http requires --token or LBAP_MCP_TOKEN");
        return 1;
    };
    let router = mcp_cli::mcp::http_router(base_url, Some(token.to_string()));
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("mcp-cli cannot bind {addr}: {e}");
            return 1;
        }
    };
    let bound = listener.local_addr().unwrap_or(addr);
    println!("mcp-cli serving MCP over Streamable HTTP on http://{bound}/mcp");
    if let Err(e) = axum::serve(listener, router).await {
        eprintln!("mcp-cli http failed: {e}");
        return 1;
    }
    0
}
