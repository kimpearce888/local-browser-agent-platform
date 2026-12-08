//! LBAP v5.0 `lbap` CLI as a library (M2-08a, ADR-031) plus the dual-era
//! MCP protocol constants the M2-08b `rmcp` server will implement.
//!
//! Contract (PSD §3.6, ADR-031):
//! - Exactly ONE JSON document on stdout per invocation — on success the
//!   API's response verbatim, on failure `{"ok": false, ...}` describing
//!   the failure honestly.
//! - Stable exit codes: `0` ok, `1` usage, `2` transport (server down,
//!   unreachable), `3` API error (HTTP >= 400, body carried verbatim),
//!   `4` non-JSON response (never silently swallowed).
//! - Command groups mirror the VERIFIED route inventory only; the long
//!   tail is always reachable via `lbap api METHOD PATH [--json BODY]`.
//! - Base URL: `--base-url` flag > `LBAP_BASE_URL` env > the api-server
//!   default `http://127.0.0.1:8674` (loopback-only law, PSD §3.4).

use clap::{Parser, Subcommand};
use reqwest::blocking::Client;
use serde_json::{json, Value};
use std::time::Duration;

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

/// Stable CLI exit codes (ADR-031).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitCode {
    Ok = 0,
    Usage = 1,
    Transport = 2,
    ApiError = 3,
    BadResponse = 4,
}

#[derive(Debug)]
pub enum CliError {
    /// HTTP >= 400: the API's body is carried verbatim.
    Api { status: u16, body: Value },
    /// Server unreachable, connection refused, timeout.
    Transport(String),
    /// Bad flag payload (--json garbage, unreadable file) — the command
    /// never reached the network.
    Usage(String),
    /// Response was not JSON — never silently swallowed.
    BadResponse { status: u16, text: String },
}

impl CliError {
    #[must_use]
    pub fn exit_code(&self) -> ExitCode {
        match self {
            Self::Api { .. } => ExitCode::ApiError,
            Self::Transport(_) => ExitCode::Transport,
            Self::Usage(_) => ExitCode::Usage,
            Self::BadResponse { .. } => ExitCode::BadResponse,
        }
    }

    #[must_use]
    pub fn to_json(&self) -> Value {
        match self {
            Self::Api { status, body } => json!({
                "ok": false, "status": status, "exit": 3, "error": body,
            }),
            Self::Transport(reason) => json!({
                "ok": false, "status": Value::Null, "exit": 2, "error": reason,
            }),
            Self::Usage(reason) => json!({
                "ok": false, "status": Value::Null, "exit": 1, "error": reason,
            }),
            Self::BadResponse { status, text } => json!({
                "ok": false, "status": status, "exit": 4,
                "error": "response was not JSON", "body": text,
            }),
        }
    }
}

/// Blocking API client bound to one base URL (loopback-only law).
pub struct ApiClient {
    base: String,
    http: Client,
}

impl ApiClient {
    #[must_use]
    pub fn new(base: &str) -> Self {
        Self {
            base: base.trim_end_matches('/').to_string(),
            http: Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .expect("static client config"),
        }
    }

    /// One request; JSON in, JSON out, honest failures.
    pub fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, CliError> {
        let url = format!("{}{}", self.base, path);
        let mut builder = self.http.request(
            reqwest::Method::from_bytes(method.as_bytes()).expect("valid method"),
            &url,
        );
        if let Some(v) = body {
            builder = builder.json(v);
        }
        let response = builder
            .send()
            .map_err(|e| CliError::Transport(e.to_string()))?;
        let status = response.status().as_u16();
        let text = response
            .text()
            .map_err(|e| CliError::Transport(format!("read body: {e}")))?;
        if text.trim().is_empty() {
            // 204-style empties surface as an honest null document.
            return Ok(json!({"ok": true, "status": status, "body": Value::Null}));
        }
        let parsed: Value = serde_json::from_str(&text).map_err(|_| CliError::BadResponse {
            status,
            text: text.chars().take(400).collect(),
        })?;
        if status >= 400 {
            return Err(CliError::Api {
                status,
                body: parsed,
            });
        }
        Ok(parsed)
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "lbap",
    version,
    about = "Local Browser Agent Platform control CLI",
    after_help = "Exit codes: 0 ok, 1 usage, 2 transport, 3 API error, 4 non-JSON response."
)]
pub struct Cli {
    /// Control-plane base URL (loopback-only default matches the
    /// api-server binary).
    #[arg(
        long,
        global = true,
        env = "LBAP_BASE_URL",
        default_value = "http://127.0.0.1:8674"
    )]
    pub base_url: String,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum IamCmd {
    /// Bootstrap an EMPTY identity database (M4-06, ADR-046): create
    /// the schema, a platform-admin user with a ONE-TIME password
    /// (printed to stdout exactly once), and the genesis audit entry.
    /// Restore refuses an empty audit chain by design (ADR-043),
    /// so a clean install needs this before its first backup.
    Init {
        /// SQLite path of the identity database.
        #[arg(long)]
        db: String,
        /// The bootstrap admin's email.
        #[arg(long)]
        admin_email: String,
        /// Display name (defaults to the email).
        #[arg(long)]
        display_name: Option<String>,
    },
    /// Snapshot the whole IAM plane (users/teams/memberships/tokens/audit) to JSON.
    Backup {
        /// Path to the SQLite control-plane database.
        #[arg(long)]
        db: String,
        /// Output snapshot file (pretty JSON).
        #[arg(long)]
        out: String,
    },
    /// Restore a snapshot into a database; the audit chain is RE-VERIFIED.
    Restore {
        #[arg(long)]
        db: String,
        #[arg(long)]
        input: String,
    },
    /// Recompute the audit hash chain over the whole log.
    Verify {
        #[arg(long)]
        db: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// IAM plane (M4-03, ADR-043): backup/restore/verify the
    /// identity database locally (SQLite path) — audit chain is
    /// re-verified on restore, never silently trusted.
    Iam {
        #[command(subcommand)]
        cmd: IamCmd,
    },
    /// Workspace/agent TODO status (local file, no server needed).
    Status,
    /// Protocol/build metadata (local, no server needed).
    Version,
    /// Runs (v4): create, inspect, cancel, list, events, attachments.
    Runs {
        #[command(subcommand)]
        cmd: RunsCmd,
    },
    /// Sessions (v4): get/update via api, cost, compact, purge, queue, share.
    Sessions {
        #[command(subcommand)]
        cmd: SessionsCmd,
    },
    /// Browser sessions (v4): create, get, action (stop/pause/resume), downloads, proxy.
    Browsers {
        #[command(subcommand)]
        cmd: BrowsersCmd,
    },
    /// Workspaces (v4): create, get, size, files.
    Workspaces {
        #[command(subcommand)]
        cmd: WorkspacesCmd,
    },
    /// Profiles (v4) and the v1 read-model.
    Profiles {
        #[command(subcommand)]
        cmd: ProfilesCmd,
    },
    /// Extensions (v4): upload/list/get/delete.
    Extensions {
        #[command(subcommand)]
        cmd: ExtensionsCmd,
    },
    /// Network policies (v4): create/list/delete.
    Policies {
        #[command(subcommand)]
        cmd: PoliciesCmd,
    },
    /// Integrations (v4): list, categories, provider detail/status.
    Integrations {
        #[command(subcommand)]
        cmd: IntegrationsCmd,
    },
    /// Skills (v1, ADR-030): list/get/put/delete the file-layout registry.
    Skills {
        #[command(subcommand)]
        cmd: SkillsCmd,
    },
    /// Challenge/CAPTCHA (v1, ADR-029): detect/get/handoff/resolve/solve.
    Challenges {
        #[command(subcommand)]
        cmd: ChallengesCmd,
    },
    /// Local read-model (v1): diagnostics, models, agents.
    Info {
        #[command(subcommand)]
        cmd: InfoCmd,
    },
    /// Raw passthrough: any method, any path, optional JSON body.
    Api {
        /// HTTP method (GET, POST, PUT, PATCH, DELETE, ...).
        method: String,
        /// Absolute API path, e.g. /api/v4/sessions/{id}.
        path: String,
        /// JSON body (verbatim string, must parse as JSON when present).
        #[arg(long)]
        json: Option<String>,
    },
    /// Local feedback sink (v4): accepts any JSON payload.
    Feedback {
        /// JSON body (verbatim string).
        #[arg(long)]
        json: String,
    },
    /// Wallet/stripe link status (v4; local platform reports unlinked).
    StripeLink,
}

#[derive(Debug, Subcommand)]
pub enum RunsCmd {
    /// Create a run (`POST /api/v4/runs`).
    Create {
        #[arg(long)]
        task: String,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        session_id: Option<String>,
        #[arg(long)]
        workspace_id: Option<String>,
        #[arg(long)]
        idempotency_key: Option<String>,
        /// Comma-separated skill names (ADR-030 local extension).
        #[arg(long)]
        skills: Option<String>,
        /// Raw JSON merged verbatim (full-fidelity escape hatch).
        #[arg(long)]
        json: Option<String>,
    },
    /// Fetch a run (`GET /api/v4/runs/{id}`).
    Get { id: String },
    /// Fetch run status (`GET /api/v4/runs/{id}/status`).
    Status { id: String },
    /// Cancel a run (`POST /api/v4/runs/{id}/cancel`).
    Cancel { id: String },
    /// Stream of run events (`GET /api/v4/runs/{id}/events`).
    Events { id: String },
    /// Attachments metadata (`GET /api/v4/runs/{id}/attachments`).
    Attachments { id: String },
    /// List runs (`GET /api/v4/runs`).
    List {
        #[arg(long)]
        cursor: Option<String>,
        #[arg(long)]
        limit: Option<u32>,
    },
}

#[derive(Debug, Subcommand)]
pub enum SessionsCmd {
    /// Fetch a session (`GET /api/v4/sessions/{id}`).
    Get { id: String },
    /// List sessions (`GET /api/v4/sessions`).
    List {
        #[arg(long)]
        cursor: Option<String>,
        #[arg(long)]
        limit: Option<u32>,
    },
    /// Cost summary (`GET .../cost`).
    Cost { id: String },
    /// Set cost cap (`POST .../cost-cap`, `--json '{"costCapUsd": 5}'`).
    CostCap {
        id: String,
        #[arg(long)]
        json: String,
    },
    /// Compact context (`POST .../compact`, optional `--json`).
    Compact {
        id: String,
        #[arg(long)]
        json: Option<String>,
    },
    /// Purge a session (`POST .../purge`).
    Purge { id: String },
    /// Append a queue message (`POST .../queue`, `--json` body).
    QueueAppend {
        id: String,
        #[arg(long)]
        json: String,
    },
    /// List queue messages (`GET .../queue`).
    QueueList { id: String },
    /// Delete one queue message (`DELETE .../queue/{messageId}`).
    QueueDelete { id: String, message_id: String },
    /// Read the share link (`GET .../share`).
    ShareGet { id: String },
    /// Create the share link (`POST .../share`).
    ShareCreate { id: String },
    /// Update the share link (`PUT .../share`, e.g. revoke: `--active false`).
    ShareSet {
        id: String,
        #[arg(long)]
        active: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum BrowsersCmd {
    /// Create a browser session (`POST /api/v4/browsers`).
    Create {
        #[arg(long)]
        json: Option<String>,
    },
    /// List browser sessions (`GET /api/v4/browsers`).
    List,
    /// Fetch one (`GET /api/v4/browsers/{id}`).
    Get { id: String },
    /// Action: stop | pause | resume (`PATCH .../{id}`).
    Action {
        id: String,
        #[arg(default_value = "stop")]
        action: String,
    },
    /// Downloads metadata (`GET .../{id}/downloads`).
    Downloads { id: String },
    /// Proxy binding (`GET .../{id}/proxy`; update via `lbap api PATCH`).
    Proxy { id: String },
}

#[derive(Debug, Subcommand)]
pub enum WorkspacesCmd {
    /// Create a workspace (`POST /api/v4/workspaces`).
    Create {
        #[arg(long)]
        name: String,
    },
    /// Fetch one (`GET /api/v4/workspaces/{id}`).
    Get { id: String },
    /// Size summary (`GET .../{id}/size`).
    Size { id: String },
    /// File listing (`GET .../{id}/files`).
    Files { id: String },
}

#[derive(Debug, Subcommand)]
pub enum ProfilesCmd {
    /// List profiles (`GET /api/v4/profiles`).
    List,
    /// Create a profile (`POST /api/v4/profiles`, `--json` body).
    Create {
        #[arg(long)]
        json: String,
    },
    /// Fetch one (`GET /api/v4/profiles/{id}`).
    Get { id: String },
}

#[derive(Debug, Subcommand)]
pub enum ExtensionsCmd {
    /// List extensions (`GET /api/v4/extensions`).
    List,
    /// Register an extension from a ZIP file (base64 in `--json` body).
    Create {
        #[arg(long)]
        json: String,
    },
    /// Fetch one (`GET /api/v4/extensions/{id}`).
    Get { id: String },
    /// Delete one (`DELETE /api/v4/extensions/{id}`).
    Delete { id: String },
}

#[derive(Debug, Subcommand)]
pub enum PoliciesCmd {
    /// List policies (`GET /api/v4/network-policies`).
    List,
    /// Create a policy (`POST /api/v4/network-policies`, `--json` body).
    Create {
        #[arg(long)]
        json: String,
    },
    /// Delete one (`DELETE /api/v4/network-policies/{id}`).
    Delete { id: String },
}

#[derive(Debug, Subcommand)]
pub enum IntegrationsCmd {
    /// List integrations (`GET /api/v4/integrations`).
    List,
    /// List categories (`GET /api/v4/integrations/categories`).
    Categories,
    /// Provider detail (`GET /api/v4/integrations/{provider}`).
    Get { provider: String },
    /// Provider status (`GET /api/v4/integrations/{provider}/status`).
    Status { provider: String },
}

#[derive(Debug, Subcommand)]
pub enum SkillsCmd {
    /// List the registry (`GET /api/v1/skills`).
    List,
    /// Fetch a skill with contents (`GET /api/v1/skills/{name}`).
    Get { name: String },
    /// Store a skill from files (`PUT /api/v1/skills/{name}`).
    Put {
        name: String,
        #[arg(long)]
        skill_md: String,
        #[arg(long)]
        helpers: Option<String>,
    },
    /// Store a skill from inline content (MCP tool path; same PUT route).
    PutInline {
        name: String,
        skill_md: String,
        helpers: Option<String>,
    },
    /// Delete a skill (`DELETE /api/v1/skills/{name}`).
    Delete { name: String },
}

#[derive(Debug, Subcommand)]
pub enum ChallengesCmd {
    /// Detect on a live session (`POST .../challenge/detect`).
    Detect { session_id: String },
    /// Latest durable report (`GET .../challenge`).
    Get { session_id: String },
    /// Request human handoff (`POST .../challenge/handoff`).
    Handoff { session_id: String },
    /// Resolve/clear the report (`DELETE .../challenge`).
    Resolve { session_id: String },
    /// Dispatch the external solver (`POST .../challenge/solve`).
    Solve { session_id: String },
}

#[derive(Debug, Subcommand)]
pub enum InfoCmd {
    /// Diagnostics snapshot (`GET /api/v1/diagnostics`).
    Diagnostics,
    /// Discovered local models (`GET /api/v1/models`).
    Models,
    /// Agent status (`GET /api/v1/agents`).
    Agents,
}

/// Build the `status` payload; `root` is the repo/workspace root to inspect.
#[must_use]
pub fn status_payload(root: &std::path::Path) -> Value {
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
            json!({
                "status": "ok",
                "milestone": "M0",
                "todo": {
                    "done": done, "in_progress": in_progress,
                    "pending": pending, "blocked": blocked
                },
            })
        }
        Err(e) => json!({"status": "error", "reason": e.to_string()}),
    }
}

/// Parse a verbatim JSON flag into a Value (usage error on garbage).
fn parse_json_arg(raw: &str) -> Result<Value, CliError> {
    serde_json::from_str(raw).map_err(|e| CliError::Usage(format!("--json is not valid JSON: {e}")))
}

fn comma_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

fn read_file(path: &str) -> Result<String, CliError> {
    std::fs::read_to_string(path).map_err(|e| CliError::Usage(format!("cannot read {path}: {e}")))
}

/// Dispatch one command against the API; returns the JSON document.
/// Local commands (status/version) never touch the network.
/// Local IAM plane operations (ADR-043 §5): no server round-trip.
fn iam_payload(cmd: &IamCmd) -> Result<Value, CliError> {
    match cmd {
        IamCmd::Init {
            db,
            admin_email,
            display_name,
        } => {
            let database = storage::Db::open(std::path::Path::new(db))
                .map_err(|e| CliError::Usage(format!("open {db}: {e}")))?;
            // One-time bootstrap password from the CSPRNG token
            // generator (32 chars; the operator rotates it on first
            // login). Printed ONCE here, never stored in plaintext.
            let temp_password = storage::iam::generate_api_token();
            let user = storage::iam::IamStore::create_user(
                &database,
                admin_email,
                display_name.as_deref().unwrap_or(admin_email),
                Some(&temp_password),
                true, // platform admin — the bootstrap account
            )
            .map_err(|e| CliError::Usage(format!("create user: {e}")))?;
            // Genesis audit entry — an empty audit chain is refused by
            // verify AND restore, so init writes the first entry.
            let detail = serde_json::json!({
                "action": "iam.init",
                "admin_user_id": user.id,
                "admin_email": admin_email,
            });
            storage::iam::IamStore::audit(
                &database,
                Some(&user.id),
                None,
                "iam.init",
                &format!("user:{}", user.id),
                &detail.to_string(),
            )
            .map_err(|e| CliError::Usage(format!("audit: {e}")))?;
            Ok(json!({
                "ok": true,
                "op": "init",
                "db": db,
                "admin_user_id": user.id,
                "admin_email": admin_email,
                "temp_password": temp_password,
            }))
        }
        IamCmd::Backup { db, out } => {
            let database = storage::Db::open(std::path::Path::new(db))
                .map_err(|e| CliError::Usage(format!("open {db}: {e}")))?;
            let bytes = iam::backup_to_path(&database, std::path::Path::new(out))
                .map_err(|e| CliError::Usage(format!("backup: {e}")))?;
            Ok(json!({ "ok": true, "op": "backup", "db": db, "out": out, "bytes": bytes }))
        }
        IamCmd::Restore { db, input } => {
            let database = storage::Db::open(std::path::Path::new(db))
                .map_err(|e| CliError::Usage(format!("open {db}: {e}")))?;
            let summary = iam::restore_from_path(&database, std::path::Path::new(input))
                .map_err(|e| CliError::Usage(format!("restore: {e}")))?;
            Ok(serde_json::to_value(&summary)
                .map(|mut v| {
                    v["ok"] = json!(true);
                    v["op"] = json!("restore");
                    v
                })
                .map_err(|e| CliError::Usage(format!("summary: {e}")))?)
        }
        IamCmd::Verify { db } => {
            let database = storage::Db::open(std::path::Path::new(db))
                .map_err(|e| CliError::Usage(format!("open {db}: {e}")))?;
            match storage::iam::IamStore::verify_audit_chain(&database) {
                Ok(head) => {
                    Ok(json!({ "ok": true, "op": "verify", "db": db, "chain_head": head.hash }))
                }
                Err(e) => {
                    Ok(json!({ "ok": false, "op": "verify", "db": db, "error": e.to_string() }))
                }
            }
        }
    }
}

pub fn execute(client: &ApiClient, command: &Command) -> Result<Value, CliError> {
    match command {
        Command::Iam { cmd } => iam_payload(cmd),
        Command::Status => {
            let root = std::env::var("LBAP_ROOT")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|_| std::env::current_dir().unwrap_or_default());
            Ok(status_payload(&root))
        }
        Command::Version => Ok(json!({
            "name": "lbap",
            "version": env!("CARGO_PKG_VERSION"),
            "spec": "5.0",
            "mcp_eras": McpEra::supported_eras()
                .iter()
                .map(|e| e.protocol_version())
                .collect::<Vec<_>>(),
        })),
        Command::Api { method, path, json } => {
            let body = json.as_deref().map(parse_json_arg).transpose()?;
            client.request(method, path, body.as_ref())
        }
        Command::Feedback { json } => {
            let body = parse_json_arg(json)?;
            client.request("POST", "/api/v4/feedback", Some(&body))
        }
        Command::StripeLink => client.request("GET", "/api/v4/stripe-link", None),
        Command::Runs { cmd } => match cmd {
            RunsCmd::Create {
                task,
                model,
                session_id,
                workspace_id,
                idempotency_key,
                skills,
                json,
            } => {
                let mut body = serde_json::Map::new();
                body.insert("task".into(), json!(task));
                if let Some(m) = model {
                    body.insert("model".into(), json!(m));
                }
                if let Some(s) = session_id {
                    body.insert("sessionId".into(), json!(s));
                }
                if let Some(w) = workspace_id {
                    body.insert("workspaceId".into(), json!(w));
                }
                if let Some(k) = idempotency_key {
                    body.insert("idempotencyKey".into(), json!(k));
                }
                if let Some(s) = skills {
                    body.insert("skills".into(), json!(comma_list(s)));
                }
                if let Some(raw) = json {
                    let extra = parse_json_arg(raw)?;
                    if let Value::Object(map) = extra {
                        for (k, v) in map {
                            body.insert(k, v);
                        }
                    }
                }
                client.request("POST", "/api/v4/runs", Some(&Value::Object(body)))
            }
            RunsCmd::Get { id } => client.request("GET", &format!("/api/v4/runs/{id}"), None),
            RunsCmd::Status { id } => {
                client.request("GET", &format!("/api/v4/runs/{id}/status"), None)
            }
            RunsCmd::Cancel { id } => {
                client.request("POST", &format!("/api/v4/runs/{id}/cancel"), None)
            }
            RunsCmd::Events { id } => {
                client.request("GET", &format!("/api/v4/runs/{id}/events"), None)
            }
            RunsCmd::Attachments { id } => {
                client.request("GET", &format!("/api/v4/runs/{id}/attachments"), None)
            }
            RunsCmd::List { cursor, limit } => {
                let mut q = Vec::new();
                if let Some(c) = cursor {
                    q.push(format!("cursor={c}"));
                }
                if let Some(l) = limit {
                    q.push(format!("limit={l}"));
                }
                let suffix = if q.is_empty() {
                    String::new()
                } else {
                    format!("?{}", q.join("&"))
                };
                client.request("GET", &format!("/api/v4/runs{suffix}"), None)
            }
        },
        Command::Sessions { cmd } => match cmd {
            SessionsCmd::Get { id } => {
                client.request("GET", &format!("/api/v4/sessions/{id}"), None)
            }
            SessionsCmd::List { cursor, limit } => {
                let mut q = Vec::new();
                if let Some(c) = cursor {
                    q.push(format!("cursor={c}"));
                }
                if let Some(l) = limit {
                    q.push(format!("limit={l}"));
                }
                let suffix = if q.is_empty() {
                    String::new()
                } else {
                    format!("?{}", q.join("&"))
                };
                client.request("GET", &format!("/api/v4/sessions{suffix}"), None)
            }
            SessionsCmd::Cost { id } => {
                client.request("GET", &format!("/api/v4/sessions/{id}/cost"), None)
            }
            SessionsCmd::CostCap { id, json } => {
                let body = parse_json_arg(json)?;
                client.request(
                    "POST",
                    &format!("/api/v4/sessions/{id}/cost-cap"),
                    Some(&body),
                )
            }
            SessionsCmd::Compact { id, json } => {
                let body = json.as_deref().map(parse_json_arg).transpose()?;
                client.request(
                    "POST",
                    &format!("/api/v4/sessions/{id}/compact"),
                    body.as_ref(),
                )
            }
            SessionsCmd::Purge { id } => {
                client.request("POST", &format!("/api/v4/sessions/{id}/purge"), None)
            }
            SessionsCmd::QueueAppend { id, json } => {
                let body = parse_json_arg(json)?;
                client.request("POST", &format!("/api/v4/sessions/{id}/queue"), Some(&body))
            }
            SessionsCmd::QueueList { id } => {
                client.request("GET", &format!("/api/v4/sessions/{id}/queue"), None)
            }
            SessionsCmd::QueueDelete { id, message_id } => client.request(
                "DELETE",
                &format!("/api/v4/sessions/{id}/queue/{message_id}"),
                None,
            ),
            SessionsCmd::ShareGet { id } => {
                client.request("GET", &format!("/api/v4/sessions/{id}/share"), None)
            }
            SessionsCmd::ShareCreate { id } => {
                client.request("POST", &format!("/api/v4/sessions/{id}/share"), None)
            }
            SessionsCmd::ShareSet { id, active } => {
                let active = match active.as_str() {
                    "true" => true,
                    "false" => false,
                    other => {
                        return Err(CliError::Usage(format!(
                            "--active must be 'true' or 'false', got '{other}'"
                        )))
                    }
                };
                client.request(
                    "PUT",
                    &format!("/api/v4/sessions/{id}/share"),
                    Some(&json!({"isActive": active})),
                )
            }
        },
        Command::Browsers { cmd } => match cmd {
            BrowsersCmd::Create { json } => {
                let body = json.as_deref().map(parse_json_arg).transpose()?;
                client.request("POST", "/api/v4/browsers", body.as_ref())
            }
            BrowsersCmd::List => client.request("GET", "/api/v4/browsers", None),
            BrowsersCmd::Get { id } => {
                client.request("GET", &format!("/api/v4/browsers/{id}"), None)
            }
            BrowsersCmd::Action { id, action } => client.request(
                "PATCH",
                &format!("/api/v4/browsers/{id}"),
                Some(&json!({"action": action})),
            ),
            BrowsersCmd::Downloads { id } => {
                client.request("GET", &format!("/api/v4/browsers/{id}/downloads"), None)
            }
            BrowsersCmd::Proxy { id } => {
                client.request("GET", &format!("/api/v4/browsers/{id}/proxy"), None)
            }
        },
        Command::Workspaces { cmd } => match cmd {
            WorkspacesCmd::Create { name } => {
                client.request("POST", "/api/v4/workspaces", Some(&json!({"name": name})))
            }
            WorkspacesCmd::Get { id } => {
                client.request("GET", &format!("/api/v4/workspaces/{id}"), None)
            }
            WorkspacesCmd::Size { id } => {
                client.request("GET", &format!("/api/v4/workspaces/{id}/size"), None)
            }
            WorkspacesCmd::Files { id } => {
                client.request("GET", &format!("/api/v4/workspaces/{id}/files"), None)
            }
        },
        Command::Profiles { cmd } => match cmd {
            ProfilesCmd::List => client.request("GET", "/api/v4/profiles", None),
            ProfilesCmd::Create { json } => {
                let body = parse_json_arg(json)?;
                client.request("POST", "/api/v4/profiles", Some(&body))
            }
            ProfilesCmd::Get { id } => {
                client.request("GET", &format!("/api/v4/profiles/{id}"), None)
            }
        },
        Command::Extensions { cmd } => match cmd {
            ExtensionsCmd::List => client.request("GET", "/api/v4/extensions", None),
            ExtensionsCmd::Create { json } => {
                let body = parse_json_arg(json)?;
                client.request("POST", "/api/v4/extensions", Some(&body))
            }
            ExtensionsCmd::Get { id } => {
                client.request("GET", &format!("/api/v4/extensions/{id}"), None)
            }
            ExtensionsCmd::Delete { id } => {
                client.request("DELETE", &format!("/api/v4/extensions/{id}"), None)
            }
        },
        Command::Policies { cmd } => match cmd {
            PoliciesCmd::List => client.request("GET", "/api/v4/network-policies", None),
            PoliciesCmd::Create { json } => {
                let body = parse_json_arg(json)?;
                client.request("POST", "/api/v4/network-policies", Some(&body))
            }
            PoliciesCmd::Delete { id } => {
                client.request("DELETE", &format!("/api/v4/network-policies/{id}"), None)
            }
        },
        Command::Integrations { cmd } => match cmd {
            IntegrationsCmd::List => client.request("GET", "/api/v4/integrations", None),
            IntegrationsCmd::Categories => {
                client.request("GET", "/api/v4/integrations/categories", None)
            }
            IntegrationsCmd::Get { provider } => {
                client.request("GET", &format!("/api/v4/integrations/{provider}"), None)
            }
            IntegrationsCmd::Status { provider } => client.request(
                "GET",
                &format!("/api/v4/integrations/{provider}/status"),
                None,
            ),
        },
        Command::Skills { cmd } => match cmd {
            SkillsCmd::List => client.request("GET", "/api/v1/skills", None),
            SkillsCmd::Get { name } => {
                client.request("GET", &format!("/api/v1/skills/{name}"), None)
            }
            SkillsCmd::Put {
                name,
                skill_md,
                helpers,
            } => {
                let md = read_file(skill_md)?;
                let mut body = json!({"skillMd": md});
                if let Some(h) = helpers {
                    let py = read_file(h)?;
                    body["helpersPy"] = json!(py);
                }
                client.request("PUT", &format!("/api/v1/skills/{name}"), Some(&body))
            }
            SkillsCmd::PutInline {
                name,
                skill_md,
                helpers,
            } => {
                let mut body = json!({"skillMd": skill_md});
                if let Some(py) = helpers {
                    body["helpersPy"] = json!(py);
                }
                client.request("PUT", &format!("/api/v1/skills/{name}"), Some(&body))
            }
            SkillsCmd::Delete { name } => {
                client.request("DELETE", &format!("/api/v1/skills/{name}"), None)
            }
        },
        Command::Challenges { cmd } => {
            let base = |session_id: &str, suffix: &str| {
                format!("/api/v1/sessions/{session_id}/challenge{suffix}")
            };
            match cmd {
                ChallengesCmd::Detect { session_id } => {
                    client.request("POST", &base(session_id, "/detect"), None)
                }
                ChallengesCmd::Get { session_id } => {
                    client.request("GET", &base(session_id, ""), None)
                }
                ChallengesCmd::Handoff { session_id } => {
                    client.request("POST", &base(session_id, "/handoff"), None)
                }
                ChallengesCmd::Resolve { session_id } => {
                    client.request("DELETE", &base(session_id, ""), None)
                }
                ChallengesCmd::Solve { session_id } => {
                    client.request("POST", &base(session_id, "/solve"), None)
                }
            }
        }
        Command::Info { cmd } => match cmd {
            InfoCmd::Diagnostics => client.request("GET", "/api/v1/diagnostics", None),
            InfoCmd::Models => client.request("GET", "/api/v1/models", None),
            InfoCmd::Agents => client.request("GET", "/api/v1/agents", None),
        },
    }
}

/// Parse args and run to completion. Returns the exit code; prints exactly
/// one JSON document (usage errors included — clap's own stderr exit is
/// bypassed so the JSON contract holds even for bad flags).
#[must_use]
pub fn run<I: IntoIterator<Item = String>>(args: I) -> i32 {
    let parsed: Result<Cli, clap::Error> =
        Cli::try_parse_from(std::iter::once("lbap".to_string()).chain(args));
    let cli = match parsed {
        Ok(c) => c,
        Err(e) => {
            if e.kind() == clap::error::ErrorKind::DisplayVersion
                || e.kind() == clap::error::ErrorKind::DisplayHelp
            {
                e.print().expect("clap print");
                return ExitCode::Ok as i32;
            }
            println!(
                "{}",
                json!({
                    "ok": false, "exit": ExitCode::Usage as i32,
                    "error": e.to_string().lines().next().unwrap_or("usage error"),
                })
            );
            return ExitCode::Usage as i32;
        }
    };

    let client = ApiClient::new(&cli.base_url);
    match execute(&client, &cli.command) {
        Ok(doc) => {
            println!("{doc}");
            ExitCode::Ok as i32
        }
        Err(e) => {
            println!("{}", e.to_json());
            e.exit_code() as i32
        }
    }
}

/// Binary entry point (kept out of `run` so tests can capture exit codes).
pub fn main_entry() -> i32 {
    run(std::env::args().skip(1))
}

pub mod mcp;

#[cfg(test)]
mod tests {
    use super::*;

    /// M4-06 (ADR-046 §2): the clean-install bootstrap — `iam init`
    /// creates a platform admin + the GENESIS audit entry, and the
    /// resulting store backs up / restores / verifies end to end
    /// through the CLI payload path (restore refuses an empty chain,
    /// so init is the operator's required first step).
    #[test]
    fn iam_init_bootstraps_a_restorable_store() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("fresh-install.db");
        let backup_path = dir.path().join("snapshot.json");

        // INIT (local op): platform admin with a one-time password +
        // the genesis audit entry that makes the chain non-empty.
        let doc = execute(
            &ApiClient::new("http://127.0.0.1:1"),
            &Command::Iam {
                cmd: IamCmd::Init {
                    db: db_path.display().to_string(),
                    admin_email: "root@lbap.local".to_string(),
                    display_name: None,
                },
            },
        )
        .unwrap();
        assert_eq!(doc["ok"], json!(true), "{doc}");
        assert_eq!(doc["op"], json!("init"));
        let temp_password = doc["temp_password"]
            .as_str()
            .expect("one-time password printed");
        assert!(!temp_password.is_empty());
        // The password is NOT echoed anywhere else in the document.
        let dumped = doc.to_string();
        assert_eq!(
            dumped.matches(temp_password).count(),
            1,
            "password printed exactly once"
        );

        // The genesis entry makes the chain verifiable immediately.
        let verify = execute(
            &ApiClient::new("http://127.0.0.1:1"),
            &Command::Iam {
                cmd: IamCmd::Verify {
                    db: db_path.display().to_string(),
                },
            },
        )
        .unwrap();
        assert_eq!(verify["ok"], json!(true), "{verify}");

        // BACKUP -> RESTORE into a brand-new file -> VERIFY again.
        let backup = execute(
            &ApiClient::new("http://127.0.0.1:1"),
            &Command::Iam {
                cmd: IamCmd::Backup {
                    db: db_path.display().to_string(),
                    out: backup_path.display().to_string(),
                },
            },
        )
        .unwrap();
        assert_eq!(backup["ok"], json!(true));
        let restored_path = dir.path().join("restored.db");
        let restore = execute(
            &ApiClient::new("http://127.0.0.1:1"),
            &Command::Iam {
                cmd: IamCmd::Restore {
                    db: restored_path.display().to_string(),
                    input: backup_path.display().to_string(),
                },
            },
        )
        .unwrap();
        assert_eq!(restore["ok"], json!(true), "{restore}");
        let verify2 = execute(
            &ApiClient::new("http://127.0.0.1:1"),
            &Command::Iam {
                cmd: IamCmd::Verify {
                    db: restored_path.display().to_string(),
                },
            },
        )
        .unwrap();
        assert_eq!(verify2["ok"], json!(true), "{verify2}");

        // The restored store actually CONTAINS the bootstrap admin
        // (restore is not just an accepted file move).
        let db = storage::Db::open(&restored_path).unwrap();
        let user = storage::iam::IamStore::get_user_by_email(&db, "root@lbap.local")
            .unwrap()
            .expect("bootstrap admin restored");
        assert!(user.password_hash.is_some());
    }

    #[test]
    fn iam_backup_restore_verify_roundtrip_via_cli_payload() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("cp.db");
        let backup_path = dir.path().join("iam-snapshot.json");
        // Seed a live IAM plane: user + password + team + audit rows.
        let db = storage::Db::open(&db_path).unwrap();
        let owner =
            storage::iam::IamStore::create_user(&db, "o@x", "O", Some("pw"), false).unwrap();
        let team = storage::iam::IamStore::create_team(&db, "cli-team").unwrap();
        storage::iam::IamStore::add_member(&db, &team.id, &owner.id, storage::iam::ROLE_OWNER)
            .unwrap();
        storage::iam::IamStore::audit(&db, Some(&owner.id), None, "cli.seed", "r1", "{}").unwrap();

        // BACKUP (local op, no server).
        let doc = execute(
            &ApiClient::new("http://127.0.0.1:1"),
            &Command::Iam {
                cmd: IamCmd::Backup {
                    db: db_path.display().to_string(),
                    out: backup_path.display().to_string(),
                },
            },
        )
        .unwrap();
        assert_eq!(doc["ok"], json!(true));
        assert!(
            backup_path.metadata().unwrap().len() > 0,
            "snapshot written"
        );

        // RESTORE into a FRESH database; the chain re-verification runs
        // inside restore and would REFUSE a tampered snapshot.
        let fresh_path = dir.path().join("fresh.db");
        let doc = execute(
            &ApiClient::new("http://127.0.0.1:1"),
            &Command::Iam {
                cmd: IamCmd::Restore {
                    db: fresh_path.display().to_string(),
                    input: backup_path.display().to_string(),
                },
            },
        )
        .unwrap();
        assert_eq!(doc["ok"], json!(true));
        assert_eq!(doc["users"], json!(1));
        assert_eq!(doc["audit_rows"], json!(1));

        // VERIFY recomputes the chain on the restored database.
        let doc = execute(
            &ApiClient::new("http://127.0.0.1:1"),
            &Command::Iam {
                cmd: IamCmd::Verify {
                    db: fresh_path.display().to_string(),
                },
            },
        )
        .unwrap();
        assert_eq!(doc["ok"], json!(true));
        assert!(doc["chain_head"].as_str().unwrap().len() == 64, "{doc}");

        // Credentials survive the roundtrip (login works on the restore).
        let fresh = storage::Db::open(&fresh_path).unwrap();
        assert!(storage::iam::IamStore::login_password(&fresh, "o@x", "pw").is_ok());
    }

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
