//! Provider discovery engine (PSD §3.2, M1-06): probes local inference
//! servers over loopback-only HTTP, lists models with context lengths and
//! vision capability, and resolves worker model specs
//! (`LBAP_MODEL_SPEC_JSON` — consumed by `host_worker/model_factory.py`).
//!
//! Posture mirrors ADR-014's CDP URL validation: only loopback hosts
//! (127.0.0.1, localhost, [::1]) over plain HTTP — the probe never leaves
//! the machine, so no TLS is involved, and non-loopback targets are
//! rejected BEFORE any network byte is sent.
//!
//! Upstream response shapes are pinned from primary docs (2026-12):
//! - LM Studio v1 REST (`/api/v1/models`): `{"models":[{key, type,
//!   publisher, architecture, max_context_length, loaded_instances[
//!   {id, config:{context_length}}], capabilities{vision,
//!   trained_for_tool_use}}]}` — lmstudio.ai/docs/developer/rest/list.
//! - Ollama (`/api/tags` + `POST /api/show`): tags →
//!   `{"models":[{name, model, size, digest, details{...}}]}`; show →
//!   `model_info` with dot-namespaced `"<arch>.context_length"` and a
//!   `capabilities` array containing `"vision"` — ollama docs api.md.
//! - OpenAI-compatible (vLLM/SGLang/llama.cpp/generic, Unsloth Studio):
//!   `{"data":[{id, ..., max_model_len?}]}`.

use std::time::Duration;

use serde_json::{json, Value};

use crate::providers::ProviderKind;

/// How long a single discovery probe may take (local servers answer in ms).
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum DiscoveryError {
    #[error("non-loopback URL {0:?} rejected: discovery probes never leave the machine")]
    NonLoopback(String),

    #[error("probe to {0} failed: {1}")]
    Http(String, String),

    #[error("response from {0} is not the expected JSON shape: {1}")]
    Json(String, String),
}

/// One model found on a provider's discovery endpoint.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DiscoveredModel {
    /// Provider this model came from.
    pub provider: String,
    /// Model identifier to send in inference requests (`key`/`name`/`id`).
    pub model_id: String,
    /// Model type hint (`llm`/`embedding`/`decision`/`completion`/…).
    pub model_type: String,
    /// Context length in tokens, when the provider advertises it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ctx_tokens: Option<u64>,
    /// Whether the provider advertises vision input capability.
    pub vision: bool,
    /// Whether the model is currently loaded on the server (LM Studio /
    /// Ollama; OpenAI-compatible listing servers report `false`).
    pub loaded: bool,
}

/// A resolved worker model spec — the exact JSON contract the supervisor
/// hands to `python -m host_worker --serve` via `LBAP_MODEL_SPEC_JSON`
/// (`model_factory.build_model` reads `model` and `base_url`; the rest
/// configures the runner).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ResolvedModelSpec {
    pub provider: String,
    pub base_url: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ctx_tokens: Option<u64>,
    pub vision: bool,
    /// Inference request dialect: OpenAI chat or Anthropic messages.
    pub dialect: String,
}

impl ResolvedModelSpec {
    #[must_use]
    pub fn to_worker_json(&self) -> Value {
        serde_json::to_value(self).expect("spec serializes")
    }
}

/// Inference request dialect (PSD §3.2: Unsloth Studio supports BOTH —
/// the choice is explicit configuration, never URL sniffing).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    OpenAi,
    Anthropic,
}

impl Dialect {
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "openai" => Some(Self::OpenAi),
            "anthropic" => Some(Self::Anthropic),
            _ => None,
        }
    }
}

/// Provider-level default dialect: Unsloth Studio's native surface is the
/// Anthropic-style `/v1/messages` route (see `inference_path`); every
/// other provider speaks OpenAI chat.
#[must_use]
pub fn default_dialect(kind: ProviderKind) -> Dialect {
    if kind == ProviderKind::UnslothStudio {
        Dialect::Anthropic
    } else {
        Dialect::OpenAi
    }
}

/// Resolve a spec for one discovered model (clamp policy applied by the
/// caller via `crate::clamp::max_context_chars`; dialect overrides the
/// provider default when the operator configures one explicitly).
#[must_use]
pub fn resolve_spec(
    discovered: &DiscoveredModel,
    base_url: &str,
    dialect: Option<Dialect>,
) -> ResolvedModelSpec {
    let kind = ProviderKind::parse(&discovered.provider).unwrap_or(ProviderKind::OpenAiCompatible);
    ResolvedModelSpec {
        provider: discovered.provider.clone(),
        base_url: base_url.to_string(),
        model: discovered.model_id.clone(),
        ctx_tokens: discovered.ctx_tokens,
        vision: discovered.vision,
        dialect: dialect
            .unwrap_or_else(|| default_dialect(kind))
            .as_str()
            .to_string(),
    }
}

/// Reject non-loopback URLs before any network activity (ADR-014 posture).
pub fn validate_loopback_url(url: &str) -> Result<(String, u16, String), DiscoveryError> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| DiscoveryError::NonLoopback(url.to_string()))?;
    let (authority, path) = match rest.split_once('/') {
        Some((a, p)) => (a, format!("/{p}")),
        None => (rest, "/".to_string()),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (
            h.to_string(),
            p.parse::<u16>()
                .map_err(|_| DiscoveryError::NonLoopback(url.to_string()))?,
        ),
        None => (authority.to_string(), 80),
    };
    let loopback = matches!(host.as_str(), "127.0.0.1" | "localhost" | "[::1]");
    if !loopback {
        return Err(DiscoveryError::NonLoopback(url.to_string()));
    }
    Ok((host.replace("[::1]", "::1"), port, path))
}

// ---------------------------------------------------------------------------
// Minimal loopback HTTP probe client (GET / POST-JSON over TcpStream).
// Sends `Connection: close` and reads to EOF, so both Content-Length and
// streamed responses work without a chunked-telemetry parser.
// ---------------------------------------------------------------------------

async fn probe_request(
    url: &str,
    method: &str,
    body: Option<&Value>,
    bearer: Option<&str>,
) -> Result<Value, DiscoveryError> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let (host, port, path) = validate_loopback_url(url)?;
    let connect = tokio::time::timeout(
        PROBE_TIMEOUT,
        tokio::net::TcpStream::connect((host.as_str(), port)),
    )
    .await
    .map_err(|_| DiscoveryError::Http(url.to_string(), "connect timed out".into()))?
    .map_err(|e| DiscoveryError::Http(url.to_string(), format!("connect: {e}")))?;

    let mut req =
        format!("{method} {path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n");
    if let Some(token) = bearer {
        req.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    if let Some(json_body) = body {
        req.push_str("Content-Type: application/json\r\n");
        req.push_str(&format!(
            "Content-Length: {}\r\n",
            json_body.to_string().len()
        ));
    }
    req.push_str("\r\n");

    let mut stream = connect;
    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| DiscoveryError::Http(url.to_string(), format!("write: {e}")))?;
    if let Some(json_body) = body {
        stream
            .write_all(json_body.to_string().as_bytes())
            .await
            .map_err(|e| DiscoveryError::Http(url.to_string(), format!("write body: {e}")))?;
    }

    let mut raw = Vec::new();
    tokio::time::timeout(PROBE_TIMEOUT, stream.read_to_end(&mut raw))
        .await
        .map_err(|_| DiscoveryError::Http(url.to_string(), "read timed out".into()))?
        .map_err(|e| DiscoveryError::Http(url.to_string(), format!("read: {e}")))?;

    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| DiscoveryError::Http(url.to_string(), "malformed HTTP response".into()))?;
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| DiscoveryError::Http(url.to_string(), "no status line".into()))?;
    if status != 200 {
        let detail = body
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(200)
            .collect::<String>();
        return Err(DiscoveryError::Http(
            url.to_string(),
            format!("HTTP {status}: {detail}"),
        ));
    }
    serde_json::from_str(body.trim())
        .map_err(|e| DiscoveryError::Json(url.to_string(), e.to_string()))
}

// ---------------------------------------------------------------------------
// Per-provider discovery
// ---------------------------------------------------------------------------

fn lm_studio_ctx(model: &Value) -> Option<u64> {
    // Clamp policy (ADR-016): the LOADED instance's context_length wins;
    // max_context_length is the fallback for unloaded models.
    model["loaded_instances"]
        .as_array()?
        .iter()
        .find_map(|inst| inst["config"]["context_length"].as_u64())
        .or(model["max_context_length"].as_u64())
}

fn lm_studio_vision(model: &Value) -> bool {
    model["capabilities"]["vision"].as_bool().unwrap_or(false)
}

fn ollama_ctx(show: &Value) -> Option<u64> {
    // model_info keys are dot-namespaced with an architecture prefix, e.g.
    // "llama.context_length": 8192 — match any "<arch>.context_length".
    show["model_info"].as_object()?.iter().find_map(|(k, v)| {
        if k.ends_with(".context_length") {
            v.as_u64()
        } else {
            None
        }
    })
}

fn openai_list_ctx(entry: &Value) -> Option<u64> {
    entry["max_model_len"].as_u64()
}

/// Probe one provider and list its models. `bearer` is REQUIRED for
/// Unsloth Studio (the supervisor passes the vault key REFERENCE — the
/// raw `sk-unsloth-...` never lands in logs, configs, or argv).
pub async fn discover(
    kind: ProviderKind,
    base_url: &str,
    bearer: Option<&str>,
) -> Result<Vec<DiscoveredModel>, DiscoveryError> {
    validate_loopback_url(base_url)?;
    match kind {
        ProviderKind::LmStudio => {
            let body =
                probe_request(&format!("{base_url}/api/v1/models"), "GET", None, bearer).await?;
            let models = body["models"].as_array().ok_or_else(|| {
                DiscoveryError::Json(base_url.to_string(), "missing models[]".into())
            })?;
            Ok(models
                .iter()
                .map(|m| DiscoveredModel {
                    provider: kind.as_str().to_string(),
                    model_id: m["key"].as_str().unwrap_or_default().to_string(),
                    model_type: m["type"].as_str().unwrap_or_default().to_string(),
                    ctx_tokens: lm_studio_ctx(m),
                    vision: lm_studio_vision(m),
                    loaded: m["loaded_instances"]
                        .as_array()
                        .is_some_and(|v| !v.is_empty()),
                })
                .collect())
        }
        ProviderKind::Ollama => {
            let tags = probe_request(&format!("{base_url}/api/tags"), "GET", None, bearer).await?;
            let entries = tags["models"].as_array().ok_or_else(|| {
                DiscoveryError::Json(base_url.to_string(), "missing models[]".into())
            })?;
            let mut found = Vec::new();
            for entry in entries {
                let name = entry["name"].as_str().unwrap_or_default().to_string();
                let show = probe_request(
                    &format!("{base_url}/api/show"),
                    "POST",
                    Some(&json!({ "model": name })),
                    bearer,
                )
                .await?;
                found.push(DiscoveredModel {
                    provider: kind.as_str().to_string(),
                    model_id: name,
                    model_type: "completion".to_string(),
                    ctx_tokens: ollama_ctx(&show),
                    vision: show["capabilities"]
                        .as_array()
                        .is_some_and(|c| c.iter().any(|v| v.as_str() == Some("vision"))),
                    loaded: false,
                });
            }
            Ok(found)
        }
        ProviderKind::UnslothStudio => {
            let Some(_) = bearer else {
                return Err(DiscoveryError::Http(
                    base_url.to_string(),
                    "unsloth_studio requires Authorization: Bearer sk-unsloth-... (vault reference)"
                        .into(),
                ));
            };
            let body = probe_request(&format!("{base_url}/v1/models"), "GET", None, bearer).await?;
            parse_openai_list(kind, &body, base_url)
        }
        ProviderKind::LlamaCpp
        | ProviderKind::Vllm
        | ProviderKind::Sglang
        | ProviderKind::OpenAiCompatible => {
            let body = probe_request(&format!("{base_url}/v1/models"), "GET", None, bearer).await?;
            parse_openai_list(kind, &body, base_url)
        }
    }
}

fn parse_openai_list(
    kind: ProviderKind,
    body: &Value,
    base_url: &str,
) -> Result<Vec<DiscoveredModel>, DiscoveryError> {
    let entries = body["data"]
        .as_array()
        .ok_or_else(|| DiscoveryError::Json(base_url.to_string(), "missing data[]".into()))?;
    Ok(entries
        .iter()
        .map(|m| DiscoveredModel {
            provider: kind.as_str().to_string(),
            model_id: m["id"].as_str().unwrap_or_default().to_string(),
            model_type: m["object"].as_str().unwrap_or("model").to_string(),
            ctx_tokens: openai_list_ctx(m),
            vision: m["capabilities"]
                .as_array()
                .is_some_and(|c| c.iter().any(|v| v.as_str() == Some("vision"))),
            loaded: false,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    async fn spawn_fixture(routes: axum::Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move { axum::serve(listener, routes).await.expect("serve") });
        format!("http://{addr}")
    }

    fn json_response(status: axum::http::StatusCode, body: Value) -> axum::response::Response {
        (status, axum::Json(body)).into_response()
    }

    use axum::response::IntoResponse;

    #[tokio::test]
    async fn lm_studio_v1_shape_parsed_with_loaded_ctx_priority() {
        // Shape pinned from lmstudio.ai/docs/developer/rest/list (v1 REST):
        // models[] with key/type/max_context_length/loaded_instances/capabilities.
        let body = json!({
            "models": [
                {
                    "type": "llm",
                    "key": "google/gemma-4-26b-a4b",
                    "publisher": "google",
                    "display_name": "Gemma 4",
                    "architecture": "gemma",
                    "quantization": { "name": "Q4_K_M", "bits_per_weight": 4.5 },
                    "size_bytes": 16000000000u64,
                    "loaded_instances": [
                        { "id": "inst-1", "config": { "context_length": 4096, "parallel": 4 } }
                    ],
                    "max_context_length": 262144,
                    "format": "gguf",
                    "capabilities": { "vision": true, "trained_for_tool_use": true }
                },
                {
                    "type": "llm",
                    "key": "deepseek-r1",
                    "loaded_instances": [],
                    "max_context_length": 131072
                },
                {
                    "type": "embedding",
                    "key": "text-embed",
                    "max_context_length": 2048
                }
            ]
        });
        let app = axum::Router::new().route(
            "/api/v1/models",
            axum::routing::get(move || {
                let body = body.clone();
                async move { json_response(axum::http::StatusCode::OK, body) }
            }),
        );
        let base = spawn_fixture(app).await;

        let found = discover(ProviderKind::LmStudio, &base, None)
            .await
            .expect("discover");
        assert_eq!(found.len(), 3);
        // Loaded instance's context_length WINS over max_context_length.
        assert_eq!(found[0].model_id, "google/gemma-4-26b-a4b");
        assert_eq!(found[0].ctx_tokens, Some(4096));
        assert!(found[0].loaded);
        assert!(found[0].vision, "capabilities.vision must surface");
        // Unloaded falls back to max_context_length.
        assert_eq!(found[1].ctx_tokens, Some(131072));
        assert!(!found[1].loaded);
        assert!(!found[1].vision);
        assert_eq!(found[2].model_type, "embedding");
    }

    #[tokio::test]
    async fn ollama_tags_and_show_resolve_ctx_and_vision() {
        // Shapes pinned from ollama docs api.md: /api/tags models[] and
        // POST /api/show model_info["<arch>.context_length"] + capabilities.
        let tags = json!({
            "models": [
                {
                    "name": "deepseek-r1:latest",
                    "model": "deepseek-r1:latest",
                    "modified_at": "2025-05-10T08:06:48.639712648-07:00",
                    "size": 4683075271u64,
                    "digest": "0a8c266910232fd3",
                    "details": {
                        "parent_model": "", "format": "gguf", "family": "qwen2",
                        "families": ["qwen2"], "parameter_size": "7.6B",
                        "quantization_level": "Q4_K_M"
                    }
                }
            ]
        });
        let show = json!({
            "modelfile": "FROM deepseek-r1:latest",
            "parameters": "stop <|im_end|>",
            "template": "{{ .Prompt }}",
            "details": { "family": "qwen2", "parameter_size": "7.6B" },
            "model_info": {
                "general.architecture": "llama",
                "general.parameter_count": 8030261248u64,
                "llama.context_length": 8192,
                "llama.embedding_length": 4096,
                "llama.block_count": 32,
                "tokenizer.ggml.model": "gpt2"
            },
            "capabilities": ["completion", "vision"]
        });
        let show_capture = show.clone();
        let app = axum::Router::new()
            .route(
                "/api/tags",
                axum::routing::get(move || {
                    let tags = tags.clone();
                    async move { json_response(axum::http::StatusCode::OK, tags) }
                }),
            )
            .route(
                "/api/show",
                axum::routing::post(move || {
                    let show = show_capture.clone();
                    async move { json_response(axum::http::StatusCode::OK, show) }
                }),
            );
        let base = spawn_fixture(app).await;

        let found = discover(ProviderKind::Ollama, &base, None)
            .await
            .expect("discover");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].model_id, "deepseek-r1:latest");
        // ctx read from the architecture-prefixed model_info key.
        assert_eq!(found[0].ctx_tokens, Some(8192));
        assert!(found[0].vision, "capabilities must include vision");
    }

    #[tokio::test]
    async fn unsloth_requires_bearer_and_sends_it_on_every_probe() {
        let seen_auth: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let models = json!({ "data": [ { "id": "unsloth/Qwen3-8B-GGUF" } ] });
        let auth_for_models = Arc::clone(&seen_auth);
        let app = axum::Router::new().route(
            "/v1/models",
            axum::routing::get(move |headers: axum::http::HeaderMap| {
                let models = models.clone();
                let seen = Arc::clone(&auth_for_models);
                async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .map(String::from);
                    let is_authorized = auth
                        .as_deref()
                        .is_some_and(|a| a.starts_with("Bearer sk-unsloth-"));
                    *seen.lock().await = auth;
                    if is_authorized {
                        json_response(axum::http::StatusCode::OK, models)
                    } else {
                        json_response(
                            axum::http::StatusCode::UNAUTHORIZED,
                            json!({ "error": "missing or malformed Authorization" }),
                        )
                    }
                }
            }),
        );
        let base = spawn_fixture(app).await;

        // The engine refuses to even probe without a vault key reference.
        let err = discover(ProviderKind::UnslothStudio, &base, None)
            .await
            .expect_err("unsloth without bearer must fail fast");
        assert!(err.to_string().contains("sk-unsloth-"), "err: {err}");
        assert!(
            seen_auth.lock().await.is_none(),
            "no request may be sent without the key"
        );

        // With the vault-provided bearer the probe succeeds.
        let found = discover(ProviderKind::UnslothStudio, &base, Some("sk-unsloth-demo"))
            .await
            .expect("discover with bearer");
        assert_eq!(found[0].model_id, "unsloth/Qwen3-8B-GGUF");
        let sent = seen_auth.lock().await.clone().expect("header observed");
        assert_eq!(sent, "Bearer sk-unsloth-demo");
    }

    #[tokio::test]
    async fn openai_compatible_listing_maps_max_model_len() {
        let body = json!({
            "object": "list",
            "data": [
                { "id": "Qwen/Qwen3-8B", "object": "model", "max_model_len": 40960 },
                { "id": "meta-llama/Llama-3.1-8B", "object": "model" }
            ]
        });
        let app = axum::Router::new().route(
            "/v1/models",
            axum::routing::get(move || {
                let body = body.clone();
                async move { json_response(axum::http::StatusCode::OK, body) }
            }),
        );
        let base = spawn_fixture(app).await;

        for kind in [
            ProviderKind::Vllm,
            ProviderKind::Sglang,
            ProviderKind::LlamaCpp,
            ProviderKind::OpenAiCompatible,
        ] {
            let found = discover(kind, &base, None).await.expect("discover");
            assert_eq!(found[0].ctx_tokens, Some(40960), "{kind:?}");
            assert_eq!(found[1].ctx_tokens, None, "absence tolerated");
            assert_eq!(found[0].provider, kind.as_str());
        }
    }

    #[tokio::test]
    async fn non_loopback_and_https_urls_are_rejected_before_any_network() {
        for url in [
            "http://10.0.0.5:8000",
            "http://example.com:1234",
            "https://127.0.0.1:1234",
            "http://127.0.0.1:99999",
            "ws://127.0.0.1:1234",
        ] {
            let err = discover(ProviderKind::LmStudio, url, None)
                .await
                .expect_err(url);
            assert!(
                matches!(err, DiscoveryError::NonLoopback(_)),
                "url {url}: {err}"
            );
        }
    }

    #[tokio::test]
    async fn unreachable_port_yields_a_clean_http_error() {
        // Bind then drop: the port is (almost certainly) free afterwards.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let port = listener.local_addr().expect("addr").port();
        drop(listener);

        let err = discover(
            ProviderKind::OpenAiCompatible,
            &format!("http://127.0.0.1:{port}"),
            None,
        )
        .await
        .expect_err("nothing is listening");
        assert!(matches!(err, DiscoveryError::Http(_, _)), "err: {err}");
    }

    #[tokio::test]
    async fn unexpected_shape_is_reported_not_panicked() {
        let app = axum::Router::new().route(
            "/v1/models",
            axum::routing::get(|| async {
                json_response(axum::http::StatusCode::OK, json!({ "nope": true }))
            }),
        );
        let base = spawn_fixture(app).await;
        let err = discover(ProviderKind::Vllm, &base, None)
            .await
            .expect_err("shape mismatch");
        assert!(matches!(err, DiscoveryError::Json(_, _)));
    }

    #[test]
    fn resolve_spec_defaults_and_overrides_and_worker_contract() {
        let discovered = DiscoveredModel {
            provider: "unsloth_studio".into(),
            model_id: "unsloth/Qwen3-8B-GGUF".into(),
            model_type: "model".into(),
            ctx_tokens: Some(32_768),
            vision: false,
            loaded: false,
        };
        // Unsloth's native surface is Anthropic-style /v1/messages.
        let spec = resolve_spec(&discovered, "http://127.0.0.1:8000", None);
        assert_eq!(spec.dialect, "anthropic");
        // Explicit override wins.
        let openai = resolve_spec(&discovered, "http://127.0.0.1:8000", Some(Dialect::OpenAi));
        assert_eq!(openai.dialect, "openai");

        // Non-Unsloth providers default to OpenAI chat.
        let ollama_model = DiscoveredModel {
            provider: "ollama".into(),
            model_id: "deepseek-r1:latest".into(),
            model_type: "completion".into(),
            ctx_tokens: Some(8192),
            vision: true,
            loaded: false,
        };
        let spec = resolve_spec(&ollama_model, "http://localhost:11434", None);
        assert_eq!(spec.dialect, "openai");
        assert!(spec.vision);

        // The worker contract: model_factory.build_model reads model/base_url;
        // RunnerConfig consumes ctx_tokens via the clamp formula.
        let worker_json = spec.to_worker_json();
        assert_eq!(
            worker_json,
            json!({
                "provider": "ollama",
                "base_url": "http://localhost:11434",
                "model": "deepseek-r1:latest",
                "ctx_tokens": 8192,
                "vision": true,
                "dialect": "openai"
            })
        );
        assert_eq!(
            Dialect::parse(&spec.dialect),
            Some(Dialect::OpenAi),
            "dialect round-trips"
        );
    }

    #[test]
    fn clamp_formula_applies_to_discovered_ctx() {
        // The Rust-agreed formula stays in one place: clamp.rs.
        let ctx = crate::clamp::max_context_chars(8192).expect("8192 clamps");
        assert_eq!(ctx, (8192.0_f64 * 3.0 * 0.72) as u64);
    }

    #[test]
    fn loopback_url_variants_parse() {
        assert_eq!(
            validate_loopback_url("http://localhost:11434").expect("ok"),
            ("localhost".to_string(), 11434, "/".to_string())
        );
        assert_eq!(
            validate_loopback_url("http://127.0.0.1:1234/api/v1/models").expect("ok"),
            ("127.0.0.1".to_string(), 1234, "/api/v1/models".to_string())
        );
        assert!(validate_loopback_url("http://[::1]:8000").is_ok());
        assert!(
            validate_loopback_url("http://127.0.0.1").is_ok(),
            "default port 80"
        );
    }
}
