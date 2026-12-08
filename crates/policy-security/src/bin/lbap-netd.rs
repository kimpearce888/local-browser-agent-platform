//! `lbap-netd` — the loopback egress helper daemon (PSD §3.4, ADR-048).
//!
//! Standalone, auditable, deliberately tiny: reads its entire
//! configuration from the environment, binds ONE unix socket, and
//! relays TCP only to operator-allow-listed host:port routes with the
//! full restricted-mode blocklist enforced server-side.
//!
//! Environment:
//! - `LBAP_NETD_SOCKET`  — unix socket path (required)
//! - `LBAP_NETD_TOKEN`   — shared secret (required)
//! - `LBAP_NETD_ALLOW`   — comma-separated `host:port[|ip]` routes
//!   (missing = relay NOTHING)
//! - `LBAP_NETD_MAX_RELAYS` — live relay cap (default 8)

fn main() {
    match policy_security::netd::NetdConfig::from_env() {
        Ok(cfg) => {
            let allow_n = cfg.allow.len();
            println!(
                "lbap-netd: listening on {} (allow-list: {} route(s), deny-by-default)",
                cfg.socket_path.display(),
                allow_n
            );
            if let Err(e) = policy_security::netd::serve(cfg) {
                eprintln!("lbap-netd: fatal: {e}");
                std::process::exit(1);
            }
        }
        Err(e) => {
            eprintln!("lbap-netd: configuration error: {e}");
            eprintln!("required: LBAP_NETD_SOCKET, LBAP_NETD_TOKEN; optional: LBAP_NETD_ALLOW, LBAP_NETD_MAX_RELAYS");
            std::process::exit(2);
        }
    }
}
