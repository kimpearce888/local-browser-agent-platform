//! M7-06 (ADR-061): HMAC-SHA256-signed outbound webhooks.
//!
//! Every LBAP-relevant event (runs, sessions, approvals, artifacts) is
//! fanned out to registered endpoints: one POST per webhook, signed
//! with the endpoint's secret (X-LBAP-Signature: sha256=<hex> over
//! "{timestamp}.{body}"), with an exponential-backoff retry ledger and
//! a dead-letter queue after `MAX_ATTEMPTS`. A `chat`-format webhook is
//! the generic messaging bridge (Slack-compatible `{text}` envelope)
//! for handoff/approval notifications.

use hmac::{Hmac, KeyInit, Mac};
use serde_json::{json, Value};
use sha2::Sha256;
use std::sync::Arc;
use std::time::Duration;

use crate::queries::ControlPlaneState;
use crate::v4::{err, not_found, ok, ApiResult};
use axum::extract::{Path, State};
use axum::Json;

/// Attempts before a delivery lands in the DLQ.
pub const MAX_ATTEMPTS: i64 = 6;
/// Backoff base: attempt n is retried after `2^n` seconds (capped).
pub const BACKOFF_CAP_SECS: i64 = 300;

/// X-LBAP-Signature value: sha256 hex HMAC of "{timestamp}.{body}".
#[must_use]
pub fn signature(secret: &str, timestamp: &str, body: &str) -> String {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(format!("{timestamp}.{body}").as_bytes());
    format!("sha256={}", hex_lower(&mac.finalize().into_bytes()))
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Retry delay for attempt number n (1-based): 2, 4, 8, ... capped.
#[must_use]
pub fn backoff_secs(attempt: i64) -> i64 {
    let secs = 1i64 << attempt.min(30);
    secs.min(BACKOFF_CAP_SECS)
}

/// Fan an event out to every enabled, subscribed webhook. Appends a
/// delivery ledger row per webhook, then attempts it immediately.
pub fn emit_event(state: &Arc<ControlPlaneState>, event: &str, data: Value) {
    let webhooks = match storage::WebhookStore::list(&state.db) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("lbap-webhooks: list failed, event {event} dropped: {e}");
            return;
        }
    };
    for webhook in webhooks {
        if !webhook.enabled {
            continue;
        }
        if !webhook.events.is_empty() && !webhook.events.iter().any(|e| e == event) {
            continue;
        }
        let body = webhook_body(&webhook.format, event, &data);
        let delivery_id = crate::v4b::new_lbap_id();
        if let Err(e) = storage::WebhookStore::append_delivery(
            &state.db,
            &delivery_id,
            &webhook.id,
            event,
            &body,
        ) {
            eprintln!("lbap-webhooks: delivery append failed: {e}");
            continue;
        }
        let state_clone = Arc::clone(state);
        tokio::spawn(async move {
            attempt_delivery(&state_clone, &webhook, &delivery_id).await;
        });
    }
}

/// The outbound envelope: the default JSON envelope carries the event +
/// data; `chat` shapes a Slack-compatible bridge payload.
#[must_use]
fn webhook_body(format: &str, event: &str, data: &Value) -> String {
    if format == "chat" {
        let text = format!("[LBAP {event}] {}", data);
        json!({ "text": text }).to_string()
    } else {
        json!({
            "event": event,
            "timestamp": chrono::Utc::now().to_rfc3339(),
            "data": data,
        })
        .to_string()
    }
}

/// One POST attempt with honest outcome recording: 2xx = delivered;
/// anything else schedules the exponential backoff, DLQ after max.
pub async fn attempt_delivery(
    state: &Arc<ControlPlaneState>,
    webhook: &storage::WebhookRow,
    delivery_id: &str,
) {
    let delivery = storage::WebhookStore::list_deliveries(&state.db, &webhook.id, 500)
        .ok()
        .and_then(|rows| rows.into_iter().find(|d| d.id == delivery_id));
    let Some(delivery) = delivery else {
        return;
    };
    let attempts = delivery.attempts + 1;
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            let _ = record_failure(state, delivery_id, attempts, None, &e.to_string());
            return;
        }
    };
    let timestamp = chrono::Utc::now().timestamp().to_string();
    let sig = signature(&webhook.secret, &timestamp, &delivery.payload);
    let result = client
        .post(&webhook.url)
        .header("X-LBAP-Event", &delivery.event)
        .header("X-LBAP-Timestamp", &timestamp)
        .header("X-LBAP-Signature", &sig)
        .header("X-LBAP-Delivery", delivery_id)
        .header("Content-Type", "application/json")
        .body(delivery.payload.clone())
        .send()
        .await;
    match result {
        Ok(resp) => {
            let code = resp.status().as_u16().into();
            if resp.status().is_success() {
                let _ = storage::WebhookStore::record_attempt(
                    &state.db,
                    delivery_id,
                    "delivered",
                    attempts,
                    None,
                    Some(code),
                    None,
                );
            } else {
                let _ =
                    record_failure(state, delivery_id, attempts, Some(code), "non-2xx response");
            }
        }
        Err(e) => {
            let _ = record_failure(state, delivery_id, attempts, None, &e.to_string());
        }
    }
}

fn record_failure(
    state: &Arc<ControlPlaneState>,
    delivery_id: &str,
    attempts: i64,
    code: Option<i64>,
    error: &str,
) -> Result<(), storage::StorageError> {
    if attempts >= MAX_ATTEMPTS {
        storage::WebhookStore::record_attempt(
            &state.db,
            delivery_id,
            "dlq",
            attempts,
            None,
            code,
            Some(error),
        )
    } else {
        let next =
            (chrono::Utc::now() + chrono::Duration::seconds(backoff_secs(attempts))).to_rfc3339();
        storage::WebhookStore::record_attempt(
            &state.db,
            delivery_id,
            "failed",
            attempts,
            Some(&next),
            code,
            Some(error),
        )
    }
}

/// The background retry pump: every second, re-POST due deliveries.
/// Spawned once at serve setup; exits with the process.
pub fn spawn_retry_pump(state: Arc<ControlPlaneState>) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(1));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            let now = chrono::Utc::now().to_rfc3339();
            let due = match storage::WebhookStore::due_deliveries(&state.db, &now) {
                Ok(d) => d,
                Err(_) => continue,
            };
            for delivery in due {
                let webhook = storage::WebhookStore::get(&state.db, &delivery.webhook_id)
                    .ok()
                    .flatten();
                let Some(webhook) = webhook else {
                    continue;
                };
                if !webhook.enabled {
                    continue;
                }
                attempt_delivery(&state, &webhook, &delivery.id).await;
            }
        }
    });
}

// ------------------------------------------------------------- handlers

fn webhook_json(w: &storage::WebhookRow) -> Value {
    json!({
        "id": w.id,
        "url": w.url,
        "events": w.events,
        "format": w.format,
        "enabled": w.enabled,
        "createdAt": w.created_at,
        "hasSecret": !w.secret.is_empty(),
    })
}

pub async fn create_webhook(
    State(state): State<Arc<ControlPlaneState>>,
    Json(body): Json<Value>,
) -> ApiResult {
    let id = crate::v4b::new_lbap_id();
    let events: Vec<String> = body
        .get("events")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    let row = storage::WebhookStore::create(
        &state.db,
        &id,
        body.get("url").and_then(Value::as_str).unwrap_or(""),
        body.get("secret").and_then(Value::as_str).unwrap_or(""),
        &events,
        body.get("format").and_then(Value::as_str).unwrap_or("json"),
        body.get("enabled").and_then(Value::as_bool).unwrap_or(true),
    )
    .map_err(err)?;
    ok(webhook_json(&row))
}

pub async fn list_webhooks(State(state): State<Arc<ControlPlaneState>>) -> ApiResult {
    let rows = storage::WebhookStore::list(&state.db).map_err(err)?;
    let items: Vec<Value> = rows.iter().map(webhook_json).collect();
    ok(json!({ "items": items }))
}

pub async fn update_webhook(
    State(state): State<Arc<ControlPlaneState>>,
    Path(webhook_id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let Some(enabled) = body.get("enabled").and_then(Value::as_bool) else {
        return Err(crate::v4::bad_request_pub("enabled (bool) is required"));
    };
    if !storage::WebhookStore::set_enabled(&state.db, &webhook_id, enabled).map_err(err)? {
        return Err(not_found("webhook"));
    }
    let row = storage::WebhookStore::get(&state.db, &webhook_id)
        .map_err(err)?
        .ok_or_else(|| not_found("webhook"))?;
    ok(webhook_json(&row))
}

pub async fn delete_webhook(
    State(state): State<Arc<ControlPlaneState>>,
    Path(webhook_id): Path<String>,
) -> ApiResult {
    if !storage::WebhookStore::delete(&state.db, &webhook_id).map_err(err)? {
        return Err(not_found("webhook"));
    }
    ok(json!({ "deleted": true }))
}

pub async fn list_webhook_deliveries(
    State(state): State<Arc<ControlPlaneState>>,
    Path(webhook_id): Path<String>,
) -> ApiResult {
    let limit: i64 = 100;
    let rows =
        storage::WebhookStore::list_deliveries(&state.db, &webhook_id, limit).map_err(err)?;
    let items: Vec<Value> = rows
        .iter()
        .map(|d| {
            json!({
                "id": d.id,
                "event": d.event,
                "status": d.status,
                "attempts": d.attempts,
                "nextAttemptAt": d.next_attempt_at,
                "responseCode": d.response_code,
                "lastError": d.last_error,
                "createdAt": d.created_at,
            })
        })
        .collect();
    ok(json!({ "items": items }))
}

/// Fire a REAL signed test event through the full pipeline.
pub async fn test_webhook(
    State(state): State<Arc<ControlPlaneState>>,
    Path(webhook_id): Path<String>,
) -> ApiResult {
    let webhook = storage::WebhookStore::get(&state.db, &webhook_id)
        .map_err(err)?
        .ok_or_else(|| not_found("webhook"))?;
    let delivery_id = crate::v4b::new_lbap_id();
    let body = webhook_body(
        &webhook.format,
        "webhook.test",
        &json!({"webhookId": webhook_id}),
    );
    storage::WebhookStore::append_delivery(
        &state.db,
        &delivery_id,
        &webhook_id,
        "webhook.test",
        &body,
    )
    .map_err(err)?;
    attempt_delivery(&state, &webhook, &delivery_id).await;
    let deliveries =
        storage::WebhookStore::list_deliveries(&state.db, &webhook_id, 10).map_err(err)?;
    let delivery = deliveries
        .iter()
        .find(|d| d.id == delivery_id)
        .expect("delivery just appended");
    ok(json!({
        "deliveryId": delivery_id,
        "status": delivery.status,
        "attempts": delivery.attempts,
        "nextAttemptAt": delivery.next_attempt_at,
        "responseCode": delivery.response_code,
        "lastError": delivery.last_error,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_is_a_deterministic_hmac_sha256() {
        // RFC 4231 test case 2: key "Jefe", data "what do ya want for nothing?"
        let mut mac = Hmac::<Sha256>::new_from_slice(b"Jefe").unwrap();
        mac.update(b"what do ya want for nothing?");
        assert_eq!(
            hex_lower(&mac.finalize().into_bytes()),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // The envelope form is stable: same secret/ts/body -> same sig.
        assert_eq!(signature("k", "123", "body"), signature("k", "123", "body"));
        assert_ne!(signature("k", "123", "body"), signature("k", "124", "body"));
    }

    #[test]
    fn backoff_is_exponential_and_capped() {
        assert_eq!(backoff_secs(1), 2);
        assert_eq!(backoff_secs(2), 4);
        assert_eq!(backoff_secs(3), 8);
        assert_eq!(backoff_secs(10), BACKOFF_CAP_SECS, "capped at 300s");
    }
}
