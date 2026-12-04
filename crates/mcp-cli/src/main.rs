//! LBAP v5.0 `lbap` CLI (clap, JSON output, stable exit codes) and home of
//! the dual-era MCP server constants. The `rmcp`-based MCP implementation
//! (2026-07-28 stateless core + 2025-11-25 legacy) lands in M2-08; its
//! protocol surface is fixed here today and unit-tested so the M2 work
//! cannot drift from the spec.

use clap::{Parser, Subcommand};

/// MCP protocol eras LBAP supports (PSD §3.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum McpEra {
    /// Stateless core with `server/discover`, `Mcp-Method`/`Mcp-Name`
    /// routing headers, and MRTR (most-recently-used task resume).
    Stateless2026,
    /// Legacy handshake + SSE compatibility.
    Legacy2025,
}

impl McpEra {
    #[must_use]
    pub const fn protocol_version(self) -> &'static str {
        match self {
            Self::Stateless2026 => "2026-07-28",
            Self::Legacy2025 => "2025-11-25",
        }
    }

    /// Every era LBAP must honor, newest first (used by negotiation).
    #[must_use]
    pub const fn supported_eras() -> &'static [McpEra] {
        &[McpEra::Stateless2026, McpEra::Legacy2025]
    }
}

/// Negotiate the newest protocol version the client advertises.
#[must_use]
pub fn negotiate(advertised: &str) -> Option<McpEra> {
    McpEra::supported_eras()
        .iter()
        .find(|era| era.protocol_version() == advertised)
        .copied()
}

#[derive(Debug, Parser)]
#[command(
    name = "lbap",
    version,
    about = "Local Browser Agent Platform control CLI"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Print agent/workspace status as JSON (exit 0 always; failures carry
    /// `"status": "error"` inside the JSON, keeping stable exit codes).
    Status,
    /// Print protocol/build metadata as JSON.
    Version,
}

/// Build the `status` payload; `root` is the repo/workspace root to inspect.
#[must_use]
pub fn status_payload(root: &std::path::Path) -> serde_json::Value {
    let todo_path = root.join(".agent/state/TODO.md");
    match std::fs::read_to_string(&todo_path) {
        Ok(text) => {
            let (mut done, mut in_progress, mut pending, mut blocked) = (0u32, 0u32, 0u32, 0u32);
            for line in text.lines() {
                match line.trim_start() {
                    l if l.starts_with("- [x] ") => done += 1,
                    l if l.starts_with("- [~] ") => in_progress += 1,
                    l if l.starts_with("- [ ] ") => pending += 1,
                    l if l.starts_with("- [!] ") => blocked += 1,
                    _ => {}
                }
            }
            serde_json::json!({
                "status": "ok",
                "milestone": "M0",
                "todo": {
                    "done": done, "in_progress": in_progress,
                    "pending": pending, "blocked": blocked
                },
            })
        }
        Err(e) => serde_json::json!({"status": "error", "reason": e.to_string()}),
    }
}

fn main() {
    let cli = Cli::parse();
    match cli.command {
        Command::Status => {
            let root = std::env::var("LBAP_ROOT")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|_| std::env::current_dir().unwrap_or_default());
            println!("{}", status_payload(&root));
        }
        Command::Version => {
            println!(
                "{}",
                serde_json::json!({
                    "name": "lbap",
                    "version": env!("CARGO_PKG_VERSION"),
                    "spec": "5.0",
                    "mcp_eras": McpEra::supported_eras()
                        .iter()
                        .map(|e| e.protocol_version())
                        .collect::<Vec<_>>(),
                })
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eras_expose_spec_versions() {
        assert_eq!(McpEra::Stateless2026.protocol_version(), "2026-07-28");
        assert_eq!(McpEra::Legacy2025.protocol_version(), "2025-11-25");
        assert_eq!(McpEra::supported_eras().len(), 2);
    }

    #[test]
    fn negotiation_prefers_newest_and_rejects_unknown() {
        assert_eq!(negotiate("2026-07-28"), Some(McpEra::Stateless2026));
        assert_eq!(negotiate("2025-11-25"), Some(McpEra::Legacy2025));
        assert_eq!(negotiate("1999-01-01"), None);
        assert_eq!(negotiate(""), None);
    }

    #[test]
    fn status_payload_counts_todo_boxes() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join(".agent/state");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(
            state.join("TODO.md"),
            "- [x] M0-01 done\n- [~] M0-05 active\n- [ ] M0-06 pending\n- [!] blocked\n",
        )
        .unwrap();
        let payload = status_payload(dir.path());
        assert_eq!(payload["status"], "ok");
        assert_eq!(payload["todo"]["done"], 1);
        assert_eq!(payload["todo"]["in_progress"], 1);
        assert_eq!(payload["todo"]["pending"], 1);
        assert_eq!(payload["todo"]["blocked"], 1);
    }

    #[test]
    fn status_payload_reports_missing_state_gracefully() {
        let dir = tempfile::tempdir().unwrap();
        let payload = status_payload(dir.path());
        assert_eq!(payload["status"], "error");
    }
}
