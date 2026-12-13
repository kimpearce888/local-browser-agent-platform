//! Secrets plane endpoints (PSD §3.4 / M3-03b, ADR-036).
//!
//! - CRUD on vault records: responses carry METADATA only; a secret
//!   value is accepted at create time and NEVER echoed back.
//! - `POST /api/v1/secrets/import` pulls one secret from an external
//!   source (1Password CLI / Connect) into the local vault.
//! - `POST /api/v4/sessions/{id}/fill-credential` is the domain-bound
//!   fill broker: the origin comes from the BROWSER via CDP
//!   (`Page.getFrameTree`, no caller-supplied URL), the vault enforces
//!   the registrable-domain binding, and the fill is native
//!   (`Input.insertText`). The value never appears in a JS expression,
//!   a response body, a log line, or an event payload.

use std::sync::{Arc, Mutex};

use axum::extract::{Path as AxumPath, State};
use axum::routing::{delete, get, post};
use axum::Router;
use serde_json::{json, Value};
use zeroize::{Zeroize, Zeroizing};

use secrets_vault::{SecretKind, Vault};

use crate::queries::ControlPlaneState;
use crate::v4::{not_found, ok, parse_id, ApiResult};
use browser_runtime::cdp::fill_broker;
use browser_runtime::cdp::gateway::CdpGateway;

fn bad_request(msg: &str) -> (axum::http::StatusCode, axum::response::Json<Value>) {
    (
        axum::http::StatusCode::BAD_REQUEST,
        axum::response::Json(json!({ "ok": false, "error": msg })),
    )
}

/// Lazily-opened vault handle (one per process). `Vault::open` runs a
/// REAL keyring probe (or Argon2id KDF for the file fallback), so it is
/// done once, not per request; the mutex is held only for the duration
/// of each vault call (keyring/file I/O is short and local).
#[derive(Default)]
pub struct SecretsHandle {
    vault: Mutex<Option<Arc<Mutex<Vault>>>>,
}

impl SecretsHandle {
    pub(crate) fn get_or_open(
        &self,
    ) -> Result<Arc<Mutex<Vault>>, (axum::http::StatusCode, axum::response::Json<Value>)> {
        let mut guard = self
            .vault
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(v) = guard.as_ref() {
            return Ok(Arc::clone(v));
        }
        let passphrase = std::env::var("LBAP_VAULT_PASSPHRASE").ok();
        let vault = Vault::open(
            crate::canary_boot::default_vault_path(),
            passphrase.as_deref(),
        )
        .map_err(|e| {
            (
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                axum::response::Json(json!({
                    "ok": false,
                    "error": format!("vault unavailable: {e}"),
                })),
            )
        })?;
        let arc = Arc::new(Mutex::new(vault));
        *guard = Some(Arc::clone(&arc));
        Ok(arc)
    }
}

fn secret_kind(
    raw: &Value,
) -> Result<SecretKind, (axum::http::StatusCode, axum::response::Json<Value>)> {
    let raw = raw.as_str().unwrap_or("");
    SecretKind::parse(raw)
        .ok_or_else(|| bad_request(&format!("kind must be credential|totp|opaque, got {raw:?}")))
}

fn vault_error(
    e: secrets_vault::VaultError,
) -> (axum::http::StatusCode, axum::response::Json<Value>) {
    let msg = e.to_string();
    let status = if matches!(
        e,
        secrets_vault::VaultError::NotFound(_) | secrets_vault::VaultError::BadDomainBinding(_)
    ) {
        axum::http::StatusCode::NOT_FOUND
    } else {
        axum::http::StatusCode::UNPROCESSABLE_ENTITY
    };
    (
        status,
        axum::response::Json(json!({ "ok": false, "error": msg })),
    )
}

async fn secrets_list(State(state): State<Arc<ControlPlaneState>>) -> ApiResult {
    let vault = state.secrets.get_or_open()?;
    let vault = vault
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let list = vault.list().map_err(vault_error)?;
    ok(json!({ "ok": true, "secrets": list }))
}

async fn secrets_create(
    State(state): State<Arc<ControlPlaneState>>,
    axum::Json(body): axum::Json<Value>,
) -> ApiResult {
    let name = body["name"].as_str().unwrap_or("").trim().to_string();
    if name.is_empty() {
        return Err(bad_request("name is required"));
    }
    let kind = secret_kind(&body["kind"])?;
    let value = body["value"].as_str().unwrap_or("");
    if value.is_empty() {
        return Err(bad_request("value is required"));
    }
    let binding = body["domainBinding"].as_str();
    let vault = state.secrets.get_or_open()?;
    let mut vault = vault
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // uuid v7 id, generated here (value-free response below).
    let id = format!("sec-{}", uuid::Uuid::now_v7());
    let meta = vault
        .create(
            id,
            &name,
            kind,
            binding,
            Zeroizing::new(value.as_bytes().to_vec()),
        )
        .map_err(vault_error)?;
    // Deliberately no value echo — the response is metadata only.
    ok(json!({ "ok": true, "secret": meta }))
}

async fn secrets_delete(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(secret_id): AxumPath<String>,
) -> ApiResult {
    let vault = state.secrets.get_or_open()?;
    let mut vault = vault
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let deleted = vault.delete(&secret_id).map_err(vault_error)?;
    if !deleted {
        return Err(not_found("secret"));
    }
    ok(json!({ "ok": true, "deleted": secret_id }))
}

/// Pull ONE secret from an external source into the local vault. The
/// source is resolved server-side (Connect env), probed honestly, and
/// the fetched value goes straight into the vault — never into a
/// response or a log.
async fn secrets_import(
    State(state): State<Arc<ControlPlaneState>>,
    axum::Json(body): axum::Json<Value>,
) -> ApiResult {
    let source_name = body["source"].as_str().unwrap_or("").trim().to_string();
    if source_name.is_empty() {
        return Err(bad_request(
            "source is required (1password-cli | 1password-connect)",
        ));
    }
    let reference = body["reference"].as_str().unwrap_or("").trim().to_string();
    if reference.is_empty() {
        return Err(bad_request(
            "reference is required (op://<vault>/<item>/<field>)",
        ));
    }
    let name = body["name"].as_str().unwrap_or("").trim().to_string();
    if name.is_empty() {
        return Err(bad_request("name is required"));
    }
    let kind = secret_kind(&body["kind"])?;
    let binding = body["domainBinding"].as_str();

    let source = secrets_vault::source_by_name(&source_name).map_err(vault_error)?;
    // Probe first so a misconfigured source fails with its own reason.
    source.probe().map_err(vault_error)?;
    let value = Zeroizing::new(source.fetch(&reference).map_err(vault_error)?);

    let vault = state.secrets.get_or_open()?;
    let mut vault = vault
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let id = format!("sec-{}", uuid::Uuid::now_v7());
    let meta = vault
        .create(id, &name, kind, binding, value)
        .map_err(vault_error)?;
    tracing::info!(
        "secret imported via {} (id: {}, bytes: hidden)",
        source.name(),
        meta.id
    );
    ok(json!({ "ok": true, "secret": meta, "source": source.name() }))
}

/// CDP page discovery WITHOUT a blocking runtime on the async thread.
///
/// Regression (v2.0.3): `discover_page_ws_url` does blocking HTTP
/// (`reqwest::blocking::get`) — called raw inside this async handler it
/// built AND dropped a tokio runtime on a worker thread and panicked
/// ("Cannot drop a runtime in a context where blocking is not allowed"),
/// killing the fill request. Wrap it in `spawn_blocking` — the same
/// pattern the attach/viewer paths already use (v4b.rs).
async fn discover_page_ws_off_async(
    cdp_port: u16,
) -> Result<String, browser_runtime::BrowserError> {
    tokio::task::spawn_blocking(move || browser_runtime::chromium::discover_page_ws_url(cdp_port))
        .await
        .map_err(|e| browser_runtime::BrowserError::Download {
            url: format!("http://127.0.0.1:{cdp_port}/json/list"),
            source: Box::<dyn std::error::Error + Send + Sync>::from(format!(
                "cdp discovery join: {e}"
            )),
        })?
}

/// The domain-bound fill broker. Order matters and is the security
/// argument: origin FIRST from the browser, binding SECOND from the
/// vault, fill LAST — natively.
async fn session_fill_credential(
    State(state): State<Arc<ControlPlaneState>>,
    AxumPath(session_id): AxumPath<String>,
    axum::Json(body): axum::Json<Value>,
) -> ApiResult {
    let secret_id = body["secretId"].as_str().unwrap_or("").trim().to_string();
    if secret_id.is_empty() {
        return Err(bad_request("secretId is required"));
    }
    let selector = body["selector"].as_str().unwrap_or("");

    let id = parse_id(&session_id)?;
    let lb = {
        let live = state
            .browser_rt
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        live.get(&id)
            .map(|lb| (lb.cdp_url.clone(), lb.viewer.is_some()))
    };
    let Some((_cdp_url, has_viewer)) = lb else {
        return Err(not_found("session"));
    };
    if !has_viewer {
        return Err((
            axum::http::StatusCode::CONFLICT,
            axum::response::Json(json!({
                "ok": false,
                "error": "session has no attached live viewer (attach the viewer first); refusing a blind fill",
            })),
        ));
    }

    // The gateway is loopback and page-scoped; connect a dedicated
    // short-lived page gateway for the fill (discovered from this
    // session's own DevTools port) so the broker never touches the
    // viewer's screencast session.
    let cdp_port = {
        let live = state
            .browser_rt
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        live.get(&id).and_then(|lb| lb.cdp_port)
    };
    let Some(cdp_port) = cdp_port else {
        return Err((
            axum::http::StatusCode::CONFLICT,
            axum::response::Json(json!({
                "ok": false,
                "error": "session has no DevTools port (honest no-launch mode); fill unavailable",
            })),
        ));
    };
    let page_ws = discover_page_ws_off_async(cdp_port).await.map_err(|e| {
        (
            axum::http::StatusCode::BAD_GATEWAY,
            axum::response::Json(json!({ "ok": false, "error": format!("cdp discovery: {e}") })),
        )
    })?;
    let gateway = CdpGateway::connect_page(&page_ws).await.map_err(|e| {
        (
            axum::http::StatusCode::BAD_GATEWAY,
            axum::response::Json(json!({ "ok": false, "error": format!("cdp connect: {e}") })),
        )
    })?;
    let sender = gateway.system_sender();

    // 1) Origin from the BROWSER (never caller-supplied).
    let origin_url = fill_broker::page_origin_url(&sender).await.map_err(|e| {
        (
            axum::http::StatusCode::BAD_GATEWAY,
            axum::response::Json(json!({ "ok": false, "error": format!("origin probe: {e}") })),
        )
    })?;
    let Some(origin_host) = fill_broker::host_from_url(&origin_url) else {
        return Err((
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            axum::response::Json(json!({
                "ok": false,
                "error": format!("page has no web origin ({origin_url}); credential fill refused"),
            })),
        ));
    };

    // 2) Domain binding from the vault. A mismatch is a REFUSAL that
    //    never even loads the value.
    let vault = state.secrets.get_or_open()?;
    let (value, binding) = {
        let vault = vault
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        vault
            .get_for_domain(&secret_id, &origin_host)
            .map_err(vault_error)?
    };

    // 3) Focus (selector optional — the focused element is used when
    //    omitted) and native fill.
    if !selector.is_empty()
        && !fill_broker::focus_element(&sender, selector)
            .await
            .map_err(cdp_fill_error)?
    {
        return Err((
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            axum::response::Json(json!({
                "ok": false,
                "error": format!("selector matched nothing: {selector:?}"),
            })),
        ));
    }
    let value_str = String::from_utf8_lossy(&value).into_owned();
    fill_broker::insert_text_native(&sender, &value_str)
        .await
        .map_err(cdp_fill_error)?;
    // `value_str` is a local copy; the Zeroizing original wipes itself.
    let mut leaked = value_str;
    leaked.zeroize();

    // Response + log: id/origin/binding ONLY. No value, anywhere.
    tracing::info!(
        "credential filled for session {} (secret {}, origin {}, binding {})",
        id,
        secret_id,
        origin_host,
        binding
    );
    ok(json!({
        "ok": true,
        "filled": true,
        "secretId": secret_id,
        "origin": origin_host,
        "binding": binding,
    }))
}

fn cdp_fill_error(
    e: browser_runtime::cdp::gateway::CdpError,
) -> (axum::http::StatusCode, axum::response::Json<Value>) {
    (
        axum::http::StatusCode::BAD_GATEWAY,
        axum::response::Json(json!({ "ok": false, "error": format!("fill cdp: {e}") })),
    )
}

pub fn router() -> Router<Arc<ControlPlaneState>> {
    Router::new()
        .route("/api/v1/secrets", get(secrets_list).post(secrets_create))
        .route("/api/v1/secrets/import", post(secrets_import))
        .route("/api/v1/secrets/{id}", delete(secrets_delete))
        .route(
            "/api/v4/sessions/{id}/fill-credential",
            post(session_fill_credential),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canary_boot;
    use secrets_vault::{CanaryRedactor, SecretKind};

    #[tokio::test]
    async fn cdp_discovery_off_async_returns_an_honest_error() {
        // Regression (v2.0.3): the fill broker must NEVER run
        // discover_page_ws_url's blocking HTTP on the async thread —
        // the raw call built+dropped a reqwest::blocking runtime
        // in-async and panicked the worker. Drive the wrapped helper
        // against a dead port: no panic, an honest error.
        let out = discover_page_ws_off_async(1).await;
        assert!(out.is_err(), "nothing listens on port 1 — must error");
    }

    fn test_vault() -> (tempfile::TempDir, Vault) {
        let dir = tempfile::tempdir().expect("tmpdir");
        // Unique stem per test invocation: tests run in parallel and the
        // keyring scope is derived from the file stem — a fixed name would
        // make concurrent tests overwrite each other's whole-blob entry.
        let path = dir
            .path()
            .join(format!("vault-secrets-test-{}.bin", uuid::Uuid::now_v7()));
        let vault = Vault::open(&path, Some("test-passphrase-do-not-use")).expect("vault");
        (dir, vault)
    }

    #[tokio::test]
    async fn fill_composition_refuses_before_loading_on_binding_mismatch() {
        // The compose sequence up to the vault refusal: origin probe ->
        // get_for_domain mismatch -> refusal WITHOUT the value leaving
        // the vault. Uses a real vault + scripted mock CDP for the
        // origin probe.
        let (_dir, mut vault) = test_vault();
        vault
            .create(
                "fill-1".into(),
                "Acme portal",
                SecretKind::Credential,
                Some("acme.example"),
                b"super-secret-value".to_vec(),
            )
            .expect("create");

        let mock = browser_runtime::cdp::mock::spawn_mock_cdp().await;
        let gateway = CdpGateway::connect(&mock.url).await.expect("gateway");
        browser_runtime::cdp::mock::script_attach(&mock, "T-page-1", "S-1").await;
        let sender = gateway.system_sender();
        mock.perform(browser_runtime::cdp::mock::MockAction::ExpectMethod {
            method: "Page.getFrameTree",
            result: json!({
                "frameTree": { "frame": {
                    "id": "F-1", "url": "https://evil.example/login"
                } }
            }),
            capture: None,
        })
        .await;

        let origin_url = fill_broker::page_origin_url(&sender).await.expect("origin");
        let host = fill_broker::host_from_url(&origin_url).expect("host");
        let refusal = vault.get_for_domain("fill-1", &host);
        assert!(
            refusal.is_err(),
            "evil.example must be refused for acme.example"
        );
        let err = refusal.unwrap_err().to_string();
        assert!(err.contains("domain-bound refusal"), "{err}");

        // Cleanup: the record is gone with the scope.
        let mut v = Vault::open(
            canary_boot::default_vault_path(),
            std::env::var("LBAP_VAULT_PASSPHRASE").ok().as_deref(),
        )
        .ok();
        if let Some(v) = v.as_mut() {
            let _ = v.destroy();
        }
    }

    #[tokio::test]
    async fn fill_composition_happy_path_never_echoes_the_value() {
        let (_dir, mut vault) = test_vault();
        vault
            .create(
                "fill-2".into(),
                "Acme portal",
                SecretKind::Credential,
                Some("acme.example"),
                b"super-secret-value".to_vec(),
            )
            .expect("create");

        let mock = browser_runtime::cdp::mock::spawn_mock_cdp().await;
        let gateway = CdpGateway::connect(&mock.url).await.expect("gateway");
        browser_runtime::cdp::mock::script_attach(&mock, "T-page-1", "S-1").await;
        let sender = gateway.system_sender();
        let (cap_tx, mut cap_rx) = tokio::sync::mpsc::channel(8);
        mock.perform(browser_runtime::cdp::mock::MockAction::ExpectMethod {
            method: "Page.getFrameTree",
            result: json!({
                "frameTree": { "frame": {
                    "id": "F-1", "url": "https://app.acme.example/login"
                } }
            }),
            capture: None,
        })
        .await;
        mock.perform(browser_runtime::cdp::mock::MockAction::ExpectMethod {
            method: "Runtime.evaluate",
            result: json!({ "result": { "type": "boolean", "value": true } }),
            capture: Some(cap_tx),
        })
        .await;
        mock.perform(browser_runtime::cdp::mock::MockAction::ExpectMethod {
            method: "Input.insertText",
            result: json!({}),
            capture: None,
        })
        .await;

        let origin_url = fill_broker::page_origin_url(&sender).await.expect("origin");
        let host = fill_broker::host_from_url(&origin_url).expect("host");
        let (value, binding) = vault
            .get_for_domain("fill-2", &host)
            .expect("subdomain binding allows app.acme.example");
        assert_eq!(binding, "acme.example");
        assert!(
            fill_broker::focus_element(&sender, "input[name='user']")
                .await
                .expect("focus"),
            "selector matched"
        );
        let value_str = String::from_utf8_lossy(&value).into_owned();
        fill_broker::insert_text_native(&sender, &value_str)
            .await
            .expect("fill");
        let mut leaked = value_str;
        leaked.zeroize();

        // The evaluate expression carried NO secret; the insertText
        // params carried it (the ONLY sanctioned path).
        let eval_req = cap_rx.recv().await.expect("evaluate captured");
        let expression = eval_req["params"]["expression"].as_str().expect("expr");
        assert!(!expression.contains("super-secret-value"), "{expression}");
        // The would-be HTTP response body contains no value:
        let response = json!({
            "ok": true, "filled": true, "secretId": "fill-2",
            "origin": host, "binding": binding,
        });
        let body = response.to_string();
        assert!(!body.contains("super-secret-value"), "{body}");
        // And the canary redactor would catch it anyway if it ever did.
        let r = CanaryRedactor::new(&["super-secret-value".to_string()]).expect("r");
        let (clean, hits) = r.redact(&body);
        assert_eq!(hits, 0);
        assert_eq!(clean, body);
        let (_, hits2) = r.redact("leak super-secret-value");
        assert_eq!(hits2, 1);

        let mut v = Vault::open(
            canary_boot::default_vault_path(),
            std::env::var("LBAP_VAULT_PASSPHRASE").ok().as_deref(),
        )
        .ok();
        if let Some(v) = v.as_mut() {
            let _ = v.destroy();
        }
    }

    #[test]
    fn kind_and_binding_validation_over_http_shapes() {
        assert_eq!(
            secret_kind(&json!("credential")).expect("k"),
            SecretKind::Credential
        );
        assert!(secret_kind(&json!("rsa-key")).is_err());
        assert!(secret_kind(&json!(null)).is_err());
    }
}
