//! M7-06 (ADR-061): outbound webhook endpoints and their delivery
//! ledger — HMAC-SHA256-signed POSTs with exponential backoff, a
//! delivery log per webhook, and a dead-letter queue after max
//! attempts.

use crate::{Db, StorageError};
use rusqlite::OptionalExtension;

/// One registered endpoint.
#[derive(Debug, Clone)]
pub struct WebhookRow {
    pub id: String,
    pub url: String,
    /// HMAC-SHA256 key (operator-provided; never leaves the process).
    pub secret: String,
    /// Event filter, JSON array of strings; empty = all events.
    pub events: Vec<String>,
    /// `json` (default envelope) | `chat` (text-shaped bridge payload).
    pub format: String,
    pub enabled: bool,
    pub created_at: String,
}

/// One delivery attempt ledger row.
#[derive(Debug, Clone)]
pub struct WebhookDeliveryRow {
    pub id: String,
    pub webhook_id: String,
    pub event: String,
    pub payload: String,
    /// `pending` (never attempted) | `delivered` | `failed` (retry due
    /// later) | `dlq` (attempts exhausted).
    pub status: String,
    pub attempts: i64,
    /// RFC 3339 when the next attempt is due (NULL = now/never).
    pub next_attempt_at: Option<String>,
    pub response_code: Option<i64>,
    pub last_error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

fn row_to_webhook(row: &rusqlite::Row<'_>) -> rusqlite::Result<WebhookRow> {
    let events_raw: String = row.get("events")?;
    Ok(WebhookRow {
        id: row.get("id")?,
        url: row.get("url")?,
        secret: row.get("secret")?,
        events: serde_json::from_str(&events_raw).unwrap_or_default(),
        format: row.get("format")?,
        enabled: row.get::<_, i64>("enabled")? != 0,
        created_at: row.get("created_at")?,
    })
}

fn row_to_delivery(row: &rusqlite::Row<'_>) -> rusqlite::Result<WebhookDeliveryRow> {
    Ok(WebhookDeliveryRow {
        id: row.get("id")?,
        webhook_id: row.get("webhook_id")?,
        event: row.get("event")?,
        payload: row.get("payload")?,
        status: row.get("status")?,
        attempts: row.get("attempts")?,
        next_attempt_at: row.get("next_attempt_at")?,
        response_code: row.get("response_code")?,
        last_error: row.get("last_error")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

/// Registry for outbound webhooks + deliveries (M7-06, ADR-061).
pub struct WebhookStore;

impl WebhookStore {
    /// Register an endpoint (id supplied by the caller so the response
    /// can echo it).
    #[allow(clippy::too_many_arguments)]
    pub fn create(
        db: &Db,
        id: &str,
        url: &str,
        secret: &str,
        events: &[String],
        format: &str,
        enabled: bool,
    ) -> Result<WebhookRow, StorageError> {
        if url.trim().is_empty() {
            return Err(StorageError::Invariant(
                "webhook url must not be empty".to_string(),
            ));
        }
        if !url.starts_with("http://") && !url.starts_with("https://") {
            return Err(StorageError::Invariant(
                "webhook url must be http(s)".to_string(),
            ));
        }
        if secret.trim().is_empty() {
            return Err(StorageError::Invariant(
                "webhook secret must not be empty (HMAC signing)".to_string(),
            ));
        }
        if format != "json" && format != "chat" {
            return Err(StorageError::Invariant(format!(
                "format must be json|chat, got {format:?}"
            )));
        }
        let now = chrono::Utc::now().to_rfc3339();
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO webhooks (id, url, secret, events, format, enabled, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![
                    id,
                    url.trim(),
                    secret,
                    serde_json::json!(events).to_string(),
                    format,
                    i64::from(enabled),
                    now
                ],
            )?;
            Ok(())
        })?;
        Ok(Self::get(db, id)?.expect("row just inserted"))
    }

    pub fn get(db: &Db, id: &str) -> Result<Option<WebhookRow>, StorageError> {
        db.with_conn(|conn| {
            Ok(conn
                .query_row("SELECT * FROM webhooks WHERE id = ?1", [id], row_to_webhook)
                .optional()?)
        })
    }

    pub fn list(db: &Db) -> Result<Vec<WebhookRow>, StorageError> {
        db.with_conn(|conn| {
            let mut stmt = conn.prepare("SELECT * FROM webhooks ORDER BY created_at DESC")?;
            let rows = stmt
                .query_map([], row_to_webhook)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    pub fn set_enabled(db: &Db, id: &str, enabled: bool) -> Result<bool, StorageError> {
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE webhooks SET enabled = ?2 WHERE id = ?1",
                rusqlite::params![id, i64::from(enabled)],
            )?;
            Ok(conn.changes() > 0)
        })
    }

    pub fn delete(db: &Db, id: &str) -> Result<bool, StorageError> {
        db.with_conn(|conn| {
            conn.execute("DELETE FROM webhooks WHERE id = ?1", [id])?;
            Ok(conn.changes() > 0)
        })
    }

    /// Append a delivery ledger row (status pending).
    pub fn append_delivery(
        db: &Db,
        delivery_id: &str,
        webhook_id: &str,
        event: &str,
        payload: &str,
    ) -> Result<(), StorageError> {
        let now = chrono::Utc::now().to_rfc3339();
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO webhook_deliveries
                     (id, webhook_id, event, payload, status, attempts, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 'pending', 0, ?5, ?5)",
                rusqlite::params![delivery_id, webhook_id, event, payload, now],
            )?;
            Ok(())
        })
    }

    pub fn list_deliveries(
        db: &Db,
        webhook_id: &str,
        limit: i64,
    ) -> Result<Vec<WebhookDeliveryRow>, StorageError> {
        db.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT * FROM webhook_deliveries WHERE webhook_id = ?1
                 ORDER BY created_at DESC LIMIT ?2",
            )?;
            let rows = stmt
                .query_map(rusqlite::params![webhook_id, limit], row_to_delivery)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    /// Deliveries due for (re)attempt: pending or failed with
    /// next_attempt_at <= now (or NULL).
    pub fn due_deliveries(
        db: &Db,
        now_rfc3339: &str,
    ) -> Result<Vec<WebhookDeliveryRow>, StorageError> {
        db.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT * FROM webhook_deliveries
                 WHERE (status = 'pending' AND attempts = 0)
                    OR (status = 'failed' AND (next_attempt_at IS NULL OR next_attempt_at <= ?1))
                 ORDER BY created_at ASC LIMIT 32",
            )?;
            let rows = stmt
                .query_map([now_rfc3339], row_to_delivery)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    /// Record an attempt outcome. `next_attempt_at` is Some for a
    /// scheduled retry; None + status delivered/dlq is terminal.
    pub fn record_attempt(
        db: &Db,
        delivery_id: &str,
        status: &str,
        attempts: i64,
        next_attempt_at: Option<&str>,
        response_code: Option<i64>,
        last_error: Option<&str>,
    ) -> Result<(), StorageError> {
        let now = chrono::Utc::now().to_rfc3339();
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE webhook_deliveries SET status=?2, attempts=?3,
                     next_attempt_at=?4, response_code=?5, last_error=?6, updated_at=?7
                 WHERE id=?1",
                rusqlite::params![
                    delivery_id,
                    status,
                    attempts,
                    next_attempt_at,
                    response_code,
                    last_error,
                    now
                ],
            )?;
            Ok(())
        })
    }
}
