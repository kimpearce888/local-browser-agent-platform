//! LBAP v5.0 Dual-Era MCP server (M2-08b, ADR-032) on `rmcp` 3.12.1 —
//! the official SDK for the `2026-07-28` spec, which natively carries the
//! PSD-anchored surface: stateless `server/discover`, SEP-2243
//! `Mcp-Method`/`Mcp-Name` routing headers, and the SEP-2663/MRTR task
//! model. Both eras are served by ONE handler via protocol negotiation:
//! `2026-07-28` requests are always routed statelessly by rmcp (SEP-2567),
//! `2025-11-25` requests get the legacy session/SSE path.
//!
//! Tools reuse the CLI dispatch (`mcp_cli::execute`) — the MCP tool
//! surface and the `lbap` CLI are the SAME commands over different
//! transports, so they cannot drift.

use crate::{execute, resolve_api_key, ApiClient, CliError, Command};
use rmcp::handler::server::ServerHandler;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, DiscoverResult,
    ErrorCode, ListToolsResult, ProtocolVersion, ServerCapabilities,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData as McpError, RoleServer};
use serde_json::{json, Map, Value};
use std::borrow::Cow;
use std::sync::{Arc, Mutex};

/// One MCP tool: schema + dispatch straight into a CLI `Command`.
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    /// JSON Schema for the arguments (2020-12 object schema).
    pub schema: Value,
}

macro_rules! obj_schema {
    ($($name:literal => $ty:expr),* $(,)?) => {{
        #[allow(unused_mut)]
        let mut props = Map::new();
        $(
            props.insert($name.to_string(), json!({ "type": $ty }));
        )*
        json!({
            "type": "object",
            "properties": props,
            "additionalProperties": false,
        })
    }};
}

/// The M2-08b tool surface: read-model queries + run/session/skills ops
/// (PSD §3.5). Every tool maps to exactly one CLI `Command` variant.
pub fn tool_specs() -> &'static [ToolSpec] {
    static SPECS: std::sync::OnceLock<Vec<ToolSpec>> = std::sync::OnceLock::new();
    SPECS.get_or_init(|| vec![
        ToolSpec {
            name: "lbap_diagnostics",
            description: "Control-plane diagnostics snapshot (runs, sessions, browsers, storage).",
            schema: obj_schema!(),
        },
        ToolSpec {
            name: "lbap_models",
            description: "Discovered local LLM endpoints and their capability status.",
            schema: obj_schema!(),
        },
        ToolSpec {
            name: "lbap_list_runs",
            description: "List agent runs (most recent first).",
            schema: obj_schema!("cursor" => "string", "limit" => "integer"),
        },
        ToolSpec {
            name: "lbap_get_run",
            description: "Fetch one run with its durable result fields (run_status, is_done, is_successful, usage).",
            schema: obj_schema!("id" => "string"),
        },
        ToolSpec {
            name: "lbap_run_status",
            description: "Compact status view of one run.",
            schema: obj_schema!("id" => "string"),
        },
        ToolSpec {
            name: "lbap_run_events",
            description: "Durable event stream of one run.",
            schema: obj_schema!("id" => "string"),
        },
        ToolSpec {
            name: "lbap_create_run",
            description: "Create (queue) an agent run. Skills are ADR-030 local skill names.",
            schema: obj_schema!("task" => "string", "model" => "string", "idempotencyKey" => "string", "sessionId" => "string", "workspaceId" => "string", "skills" => "array"),
        },
        ToolSpec {
            name: "lbap_cancel_run",
            description: "Cancel a run and get the full RunSummary.",
            schema: obj_schema!("id" => "string"),
        },
        ToolSpec {
            name: "lbap_list_sessions",
            description: "List durable sessions.",
            schema: obj_schema!("cursor" => "string", "limit" => "integer"),
        },
        ToolSpec {
            name: "lbap_get_session",
            description: "Fetch one session.",
            schema: obj_schema!("id" => "string"),
        },
        ToolSpec {
            name: "lbap_session_cost",
            description: "Usage/cost summary of one session (honest zeros when no price is known).",
            schema: obj_schema!("id" => "string"),
        },
        ToolSpec {
            name: "lbap_queue_append",
            description: "Append a message to a session's turn-boundary queue.",
            schema: obj_schema!("sessionId" => "string", "message" => "string"),
        },
        ToolSpec {
            name: "lbap_share_create",
            description: "Create a local/LAN share link for a session (ADR-028).",
            schema: obj_schema!("sessionId" => "string"),
        },
        ToolSpec {
            name: "lbap_share_set",
            description: "Grant or revoke a session share link (active true|false).",
            schema: obj_schema!("sessionId" => "string", "active" => "boolean"),
        },
        ToolSpec {
            name: "lbap_session_fill_credential",
            description: "Domain-bound credential fill: the broker reads the secret from the local vault and types it into the live page natively. The secret value never reaches the LLM or this tool's response.",
            schema: obj_schema!("sessionId" => "string", "secretId" => "string", "selector" => "string"),
        },
        ToolSpec {
            name: "lbap_list_browsers",
            description: "List browser sessions with live viewer metadata.",
            schema: obj_schema!(),
        },
        ToolSpec {
            name: "lbap_browser_action",
            description: "Drive a browser session: action is stop | pause | resume.",
            schema: obj_schema!("id" => "string", "action" => "string"),
        },
        ToolSpec {
            name: "lbap_list_skills",
            description: "List the local skill registry (ADR-030).",
            schema: obj_schema!(),
        },
        ToolSpec {
            name: "lbap_get_skill",
            description: "Fetch a skill's SKILL.md and helpers source.",
            schema: obj_schema!("name" => "string"),
        },
        ToolSpec {
            name: "lbap_put_skill",
            description: "Store a skill (helpers must compile under python3 -I).",
            schema: obj_schema!("name" => "string", "skillMd" => "string", "helpersPy" => "string"),
        },
        ToolSpec {
            name: "lbap_delete_skill",
            description: "Delete a skill from the registry.",
            schema: obj_schema!("name" => "string"),
        },
        ToolSpec {
            name: "lbap_detect_challenge",
            description: "Detect CAPTCHA widget vs bot wall on a live session (ADR-029).",
            schema: obj_schema!("sessionId" => "string"),
        },
        ToolSpec {
            name: "lbap_challenge_report",
            description: "Latest durable challenge report for a session (null when never detected).",
            schema: obj_schema!("sessionId" => "string"),
        },
        ToolSpec {
            name: "lbap_resume",
            description: "MRTR: resume the most recently used task — returns the latest run this server touched so a stateless client can re-attach after a crash.",
            schema: obj_schema!(),
        },
    ])
}

/// Build the CLI `Command` for one tool call. `None` when the tool name is
/// unknown. Argument coercion is defensive: wrong types become usage errors
/// that surface as tool-level failures, never as panics.
pub fn command_for(name: &str, args: &Map<String, Value>) -> Result<Command, CliError> {
    let s = |k: &str| -> Result<Option<String>, CliError> {
        match args.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(v)) => Ok(Some(v.clone())),
            Some(other) => Err(CliError::Usage(format!(
                "argument '{k}' must be a string, got {other}"
            ))),
        }
    };
    let require = |k: &str| -> Result<String, CliError> {
        s(k)?.ok_or_else(|| CliError::Usage(format!("missing required argument '{k}'")))
    };
    match name {
        "lbap_diagnostics" => Ok(Command::Info {
            cmd: crate::InfoCmd::Diagnostics,
        }),
        "lbap_models" => Ok(Command::Info {
            cmd: crate::InfoCmd::Models,
        }),
        "lbap_list_runs" => Ok(Command::Runs {
            cmd: crate::RunsCmd::List {
                cursor: s("cursor")?,
                limit: args.get("limit").and_then(Value::as_u64).map(|l| l as u32),
            },
        }),
        "lbap_get_run" => Ok(Command::Runs {
            cmd: crate::RunsCmd::Get { id: require("id")? },
        }),
        "lbap_run_status" => Ok(Command::Runs {
            cmd: crate::RunsCmd::Status { id: require("id")? },
        }),
        "lbap_run_events" => Ok(Command::Runs {
            cmd: crate::RunsCmd::Events { id: require("id")? },
        }),
        "lbap_create_run" => Ok(Command::Runs {
            cmd: crate::RunsCmd::Create {
                task: require("task")?,
                model: s("model")?,
                session_id: s("sessionId")?,
                workspace_id: s("workspaceId")?,
                idempotency_key: s("idempotencyKey")?,
                skills: args.get("skills").and_then(Value::as_array).map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect::<Vec<_>>()
                        .join(",")
                }),
                json: None,
            },
        }),
        "lbap_cancel_run" => Ok(Command::Runs {
            cmd: crate::RunsCmd::Cancel { id: require("id")? },
        }),
        "lbap_list_sessions" => Ok(Command::Sessions {
            cmd: crate::SessionsCmd::List {
                cursor: s("cursor")?,
                limit: args.get("limit").and_then(Value::as_u64).map(|l| l as u32),
            },
        }),
        "lbap_get_session" => Ok(Command::Sessions {
            cmd: crate::SessionsCmd::Get { id: require("id")? },
        }),
        "lbap_session_cost" => Ok(Command::Sessions {
            cmd: crate::SessionsCmd::Cost { id: require("id")? },
        }),
        "lbap_queue_append" => Ok(Command::Sessions {
            cmd: crate::SessionsCmd::QueueAppend {
                id: require("sessionId")?,
                json: json!({ "message": require("message")? }).to_string(),
            },
        }),
        "lbap_session_fill_credential" => Ok(Command::Sessions {
            cmd: crate::SessionsCmd::FillCredential {
                id: require("sessionId")?,
                secret_id: require("secretId")?,
                selector: s("selector")?,
            },
        }),
        "lbap_share_create" => Ok(Command::Sessions {
            cmd: crate::SessionsCmd::ShareCreate {
                id: require("sessionId")?,
            },
        }),
        "lbap_share_set" => {
            let active = match args.get("active") {
                Some(Value::Bool(b)) => *b,
                Some(Value::String(v)) if v == "true" => true,
                Some(Value::String(v)) if v == "false" => false,
                _ => {
                    return Err(CliError::Usage(
                        "argument 'active' must be true or false".into(),
                    ))
                }
            };
            Ok(Command::Sessions {
                cmd: crate::SessionsCmd::ShareSet {
                    id: require("sessionId")?,
                    active: active.to_string(),
                },
            })
        }
        "lbap_list_browsers" => Ok(Command::Browsers {
            cmd: crate::BrowsersCmd::List,
        }),
        "lbap_browser_action" => Ok(Command::Browsers {
            cmd: crate::BrowsersCmd::Action {
                id: require("id")?,
                action: require("action")?,
            },
        }),
        "lbap_list_skills" => Ok(Command::Skills {
            cmd: crate::SkillsCmd::List,
        }),
        "lbap_get_skill" => Ok(Command::Skills {
            cmd: crate::SkillsCmd::Get {
                name: require("name")?,
            },
        }),
        "lbap_put_skill" => Ok(Command::Skills {
            cmd: crate::SkillsCmd::PutInline {
                name: require("name")?,
                skill_md: require("skillMd")?,
                helpers: s("helpersPy")?,
            },
        }),
        "lbap_delete_skill" => Ok(Command::Skills {
            cmd: crate::SkillsCmd::Delete {
                name: require("name")?,
            },
        }),
        "lbap_detect_challenge" => Ok(Command::Challenges {
            cmd: crate::ChallengesCmd::Detect {
                session_id: require("sessionId")?,
            },
        }),
        "lbap_challenge_report" => Ok(Command::Challenges {
            cmd: crate::ChallengesCmd::Get {
                session_id: require("sessionId")?,
            },
        }),
        _ => Err(CliError::Usage(format!("unknown tool '{name}'"))),
    }
}

/// MRTR (most-recently-used task resume) state: every tool call that
/// produces or addresses a run records it here; `lbap_resume` returns the
/// newest entry so a stateless client can re-attach.
#[derive(Debug, Clone)]
pub struct MrtrEntry {
    pub tool: String,
    pub run_id: String,
    pub recorded_at_unix: u64,
}

/// The dual-era MCP server. Cloneable: the Streamable HTTP service factory
/// builds one per session/stateless request.
#[derive(Clone)]
pub struct LbapMcpServer {
    base_url: Arc<String>,
    mrtr: Arc<Mutex<Vec<MrtrEntry>>>,
}

impl LbapMcpServer {
    #[must_use]
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: Arc::new(base_url.into()),
            mrtr: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Shared-state constructor for the HTTP factory: every stateless
    /// request builds its own server instance, but MRTR must span them.
    #[must_use]
    pub fn with_shared_mrtr(base_url: impl Into<String>, mrtr: Arc<Mutex<Vec<MrtrEntry>>>) -> Self {
        Self {
            base_url: Arc::new(base_url.into()),
            mrtr,
        }
    }

    /// Dispatch one tool call through the CLI library on a blocking thread
    /// (the CLI client is reqwest-blocking; never block the async runtime).
    async fn dispatch(&self, name: &str, args: &Map<String, Value>) -> Result<Value, CliError> {
        let command = command_for(name, args)?;
        let base = (*self.base_url).clone();
        tokio::task::spawn_blocking(move || {
            // M13-01 (D4): MCP tool calls carry the same resolved key as
            // the CLI (flag-less path: env → loopback local-key resolution).
            let client = ApiClient::with_api_key(&base, resolve_api_key(&base, None));
            execute(&client, &command)
        })
        .await
        .map_err(|e| CliError::Transport(format!("dispatch task panicked: {e}")))?
    }

    fn record_mrtr(&self, tool: &str, doc: &Value) {
        // Any tool that addresses a run feeds MRTR; others are ignored.
        let run_id = doc
            .get("id")
            .and_then(Value::as_str)
            .or_else(|| doc.get("runId").and_then(Value::as_str))
            .map(String::from);
        if let Some(run_id) = run_id {
            let entry = MrtrEntry {
                tool: tool.to_string(),
                run_id,
                recorded_at_unix: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0),
            };
            let mut guard = self.mrtr.lock().expect("mrtr mutex");
            guard.push(entry);
            let len = guard.len();
            if len > 16 {
                guard.drain(..len - 16);
            }
        }
    }
}

impl ServerHandler for LbapMcpServer {
    /// Exactly the two PSD eras, newest first (FR-18).
    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(&[ProtocolVersion::V_2026_07_28, ProtocolVersion::V_2025_11_25])
    }

    fn get_info(&self) -> rmcp::model::ServerConfig {
        let capabilities = ServerCapabilities::builder().enable_tools().build();
        let mut info = rmcp::model::InitializeResult::new(capabilities);
        info.server_info = rmcp::model::Implementation::new("lbap-mcp", env!("CARGO_PKG_VERSION"));
        info.instructions = Some(
            "Local Browser Agent Platform. Tools mirror the `lbap` CLI; \
             all results are raw control-plane JSON. `lbap_resume` is the \
             MRTR re-attach point after a stateless client crash."
                .to_string(),
        );
        info
    }

    async fn discover(
        &self,
        _context: RequestContext<RoleServer>,
    ) -> Result<DiscoverResult, McpError> {
        // The PSD anchors `server/discover` on the stateless core; rmcp's
        // default builds it from the supported versions + server info.
        let result = DiscoverResult::from_server_info(
            self.supported_protocol_versions().into_owned(),
            self.get_info(),
        );
        Ok(result)
    }

    async fn list_tools(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let tools = tool_specs()
            .iter()
            .map(|spec| {
                let schema: Map<String, Value> =
                    spec.schema.as_object().cloned().unwrap_or_default();
                rmcp::model::Tool::new(spec.name, spec.description, Arc::new(schema))
            })
            .collect();
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let CallToolRequestParams {
            name, arguments, ..
        } = request;
        let empty = Map::new();
        let args = arguments.as_ref().unwrap_or(&empty);
        let tool = name.to_string();

        // Unknown tool names are unroutable -> protocol error (McpError),
        // everything else is a tool-level result (CallToolResult::error).
        if !tool_specs().iter().any(|s| s.name == tool) {
            return Err(McpError::new(
                ErrorCode::METHOD_NOT_FOUND,
                format!("unknown tool '{tool}'"),
                None,
            ));
        }

        // MRTR: `lbap_resume` is served from server state, not the API.
        if tool == "lbap_resume" {
            let entry = self.mrtr.lock().expect("mrtr mutex").last().cloned();
            return Ok(match entry {
                Some(entry) => {
                    let doc = json!({
                        "resumed": true,
                        "tool": entry.tool,
                        "runId": entry.run_id,
                        "recordedAtUnix": entry.recorded_at_unix,
                    });
                    let text = serde_json::to_string_pretty(&doc).expect("json");
                    let mut result = CallToolResult::success(vec![ContentBlock::text(text)]);
                    result.structured_content = Some(doc);
                    result.into()
                }
                None => {
                    let doc = json!({ "resumed": false, "reason": "no task recorded yet" });
                    let text = serde_json::to_string_pretty(&doc).expect("json");
                    let mut result = CallToolResult::error(vec![ContentBlock::text(text)]);
                    result.structured_content = Some(doc);
                    result.into()
                }
            });
        }

        match self.dispatch(&tool, args).await {
            Ok(doc) => {
                self.record_mrtr(&tool, &doc);
                let text = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| doc.to_string());
                let mut result = CallToolResult::success(vec![ContentBlock::text(text)]);
                result.structured_content = Some(doc.clone());
                Ok(result.into())
            }
            Err(e) => {
                let doc = e.to_json();
                let text = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| doc.to_string());
                Ok(CallToolResult::error(vec![ContentBlock::text(text)]).into())
            }
        }
    }
}

/// Bearer-token auth layer for the HTTP transport (PSD: "authenticated
/// Streamable HTTP"). When `token` is set, requests without
/// `Authorization: Bearer <token>` are rejected 401 before reaching rmcp.
pub async fn require_bearer(
    token: Option<String>,
    request: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
) -> Result<axum::response::Response, std::convert::Infallible> {
    match token.as_deref() {
        None => Ok(next.run(request).await),
        Some(expected) => {
            let provided = request
                .headers()
                .get(axum::http::header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer "));
            if provided == Some(expected) {
                Ok(next.run(request).await)
            } else {
                let body = axum::body::Body::from(
                    json!({ "error": "unauthorized: missing or invalid bearer token" }).to_string(),
                );
                Ok(axum::response::Response::builder()
                    .status(axum::http::StatusCode::UNAUTHORIZED)
                    .header("content-type", "application/json")
                    .body(body)
                    .expect("static response"))
            }
        }
    }
}

/// Full HTTP router for the `mcp-cli --http` mode: rmcp's Streamable HTTP
/// transport under `/mcp` behind the bearer layer. `legacy_session_mode`
/// gives `2025-11-25` clients sessions + SSE; `2026-07-28` requests are
/// always stateless (rmcp/SEP-2567). `stateless_protocol_metadata_required`
/// enforces the per-request protocol signals the PSD's stateless core
/// expects on non-discovery POSTs.
pub fn http_router(base_url: &str, token: Option<String>) -> axum::Router {
    use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
    use rmcp::transport::{StreamableHttpServerConfig, StreamableHttpService};

    let factory_base = base_url.to_string();
    // MRTR spans every stateless request instance (one server per request).
    let shared_mrtr: Arc<Mutex<Vec<MrtrEntry>>> = Arc::new(Mutex::new(Vec::new()));
    let service = StreamableHttpService::new(
        move || {
            Ok(LbapMcpServer::with_shared_mrtr(
                factory_base.clone(),
                Arc::clone(&shared_mrtr),
            ))
        },
        Arc::new(LocalSessionManager::default()),
        {
            let mut config = StreamableHttpServerConfig::default();
            // PSD FR-18: legacy 2025-11-25 clients get sessions + SSE;
            // 2026-07-28 requests are ALWAYS stateless (SEP-2567).
            config.legacy_session_mode = true;
            config.json_response = true;
            config
        },
    );
    axum::Router::new()
        .nest_service("/mcp", service)
        .layer(axum::middleware::from_fn(move |req, next| {
            require_bearer(token.clone(), req, next)
        }))
}

/// Re-export so the binary and tests can serve the stdio transport with
/// the standard initialization handshake.
pub use rmcp::serve_server;

/// The `Client` type exists on the client feature; tests enable it.
#[cfg(test)]
pub use rmcp::model::CallToolResult as _CallToolResultReexport;
