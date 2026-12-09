//! M7-04 (ADR-060): proxy provider registry — CRUD rows for the upstream
//! providers the authenticated chain proxy forwards to (direct / HTTP(S)
//! CONNECT / SOCKS5), with health state and BYO residential/sticky
//! metadata. Passwords live on the row ONLY as provided by the operator;
//! the row never logs them.

use crate::{Db, StorageError};
use core_domain::LbapId;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};

/// Provider kind: `direct` (no upstream), `http` (HTTP(S) CONNECT proxy),
/// `socks5` (RFC 1928).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    Direct,
    Http,
    Socks5,
}

impl ProviderKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Http => "http",
            Self::Socks5 => "socks5",
        }
    }
    pub fn parse(s: &str) -> Result<Self, StorageError> {
        match s {
            "direct" => Ok(Self::Direct),
            "http" => Ok(Self::Http),
            "socks5" => Ok(Self::Socks5),
            other => Err(StorageError::Invariant(format!(
                "provider kind must be direct|http|socks5, got {other:?}"
            ))),
        }
    }
}

/// Health state: `unknown` (never checked) | `healthy` | `unhealthy` |
/// `disabled` (operator-pin, never selected for rotation).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderStatus {
    Unknown,
    Healthy,
    Unhealthy,
    Disabled,
}

impl ProviderStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Healthy => "healthy",
            Self::Unhealthy => "unhealthy",
            Self::Disabled => "disabled",
        }
    }
    pub fn parse(s: &str) -> Result<Self, StorageError> {
        match s {
            "unknown" => Ok(Self::Unknown),
            "healthy" => Ok(Self::Healthy),
            "unhealthy" => Ok(Self::Unhealthy),
            "disabled" => Ok(Self::Disabled),
            other => Err(StorageError::Invariant(format!(
                "provider status must be unknown|healthy|unhealthy|disabled, got {other:?}"
            ))),
        }
    }
}

/// One upstream proxy provider.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProxyProviderRow {
    pub id: LbapId,
    pub name: String,
    pub kind: ProviderKind,
    /// Upstream endpoint WITHOUT scheme for http/socks5 (`host:port`);
    /// empty for direct.
    pub url: String,
    pub username: Option<String>,
    pub password: Option<String>,
    /// BYO residential geo hint (informational + rotation preference).
    pub country: Option<String>,
    /// BYO sticky-session metadata (informational).
    pub sticky: bool,
    /// Price the operator declared, US cents per GB — drives proxyCost.
    pub cost_per_gb_cents: Option<i64>,
    pub status: ProviderStatus,
    pub latency_ms: Option<i64>,
    pub last_checked_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

fn row_to_provider(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProxyProviderRow> {
    let kind: String = row.get("kind")?;
    let status: String = row.get("status")?;
    Ok(ProxyProviderRow {
        id: LbapId::parse(&row.get::<_, String>("id")?).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(
                0,
                rusqlite::types::Type::Text,
                e.to_string().into(),
            )
        })?,
        name: row.get("name")?,
        kind: ProviderKind::parse(&kind).unwrap_or(ProviderKind::Http),
        url: row.get("url")?,
        username: row.get("username")?,
        password: row.get("password")?,
        country: row.get("country")?,
        sticky: row.get::<_, i64>("sticky")? != 0,
        cost_per_gb_cents: row.get("cost_per_gb_cents")?,
        status: ProviderStatus::parse(&status).unwrap_or(ProviderStatus::Unknown),
        latency_ms: row.get("latency_ms")?,
        last_checked_at: row.get("last_checked_at")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

/// Registry for proxy providers (M7-04, ADR-060).
pub struct ProxyProviderStore;

impl ProxyProviderStore {
    fn validate(kind: &ProviderKind, url: &str) -> Result<(), StorageError> {
        match kind {
            ProviderKind::Direct => {
                if !url.trim().is_empty() {
                    return Err(StorageError::Invariant(
                        "direct providers carry no upstream url".to_string(),
                    ));
                }
            }
            ProviderKind::Http | ProviderKind::Socks5 => {
                let url = url.trim();
                let ok = url
                    .rsplit_once(':')
                    .map(|(h, p)| !h.trim().is_empty() && p.parse::<u16>().is_ok());
                if !ok.unwrap_or(false) {
                    return Err(StorageError::Invariant(
                        "upstream url must be host:port".to_string(),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Create a provider.
    #[allow(clippy::too_many_arguments)]
    pub fn create(
        db: &Db,
        name: &str,
        kind: &str,
        url: &str,
        username: Option<&str>,
        password: Option<&str>,
        country: Option<&str>,
        sticky: bool,
        cost_per_gb_cents: Option<i64>,
    ) -> Result<ProxyProviderRow, StorageError> {
        if name.trim().is_empty() {
            return Err(StorageError::Invariant(
                "provider name must not be empty".to_string(),
            ));
        }
        let kind = ProviderKind::parse(kind)?;
        Self::validate(&kind, url)?;
        let id = LbapId::generate();
        let now = chrono::Utc::now().to_rfc3339();
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO proxy_providers
                     (id, name, kind, url, username, password, country, sticky,
                      cost_per_gb_cents, status, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'unknown', ?10, ?10)",
                rusqlite::params![
                    id.to_string(),
                    name.trim(),
                    kind.as_str(),
                    url.trim(),
                    username.map(str::to_string),
                    password.map(str::to_string),
                    country.map(str::to_string),
                    i64::from(sticky),
                    cost_per_gb_cents,
                    now
                ],
            )?;
            Ok(())
        })?;
        Ok(Self::get(db, id)?.expect("row just inserted"))
    }

    /// Fetch one provider.
    pub fn get(db: &Db, id: LbapId) -> Result<Option<ProxyProviderRow>, StorageError> {
        let id = id.to_string();
        db.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT * FROM proxy_providers WHERE id = ?1",
                    [&id],
                    row_to_provider,
                )
                .optional()?)
        })
    }

    /// List providers, newest first.
    pub fn list(db: &Db) -> Result<Vec<ProxyProviderRow>, StorageError> {
        db.with_conn(|conn| {
            let mut stmt =
                conn.prepare("SELECT * FROM proxy_providers ORDER BY created_at DESC, id DESC")?;
            let rows = stmt
                .query_map([], row_to_provider)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    /// Update mutable fields (None = leave unchanged; kind change
    /// revalidates the url).
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        db: &Db,
        id: LbapId,
        name: Option<&str>,
        kind: Option<&str>,
        url: Option<&str>,
        username: Option<Option<&str>>,
        password: Option<Option<&str>>,
        country: Option<Option<&str>>,
        sticky: Option<bool>,
        cost_per_gb_cents: Option<Option<i64>>,
        status: Option<&str>,
    ) -> Result<Option<ProxyProviderRow>, StorageError> {
        let existing = match Self::get(db, id)? {
            Some(row) => row,
            None => return Ok(None),
        };
        let kind = match kind {
            Some(k) => ProviderKind::parse(k)?,
            None => existing.kind,
        };
        let url = url.unwrap_or(existing.url.as_str()).to_string();
        Self::validate(&kind, &url)?;
        let status = match status {
            Some(s) => ProviderStatus::parse(s)?,
            None => existing.status,
        };
        // None = leave unchanged; Some(None) = clear; Some(Some(v)) = set.
        let name = name.map(str::to_string).unwrap_or(existing.name);
        let username = username
            .map(|o| o.map(str::to_string))
            .unwrap_or(existing.username);
        let password = password
            .map(|o| o.map(str::to_string))
            .unwrap_or(existing.password);
        let country = country
            .map(|o| o.map(str::to_string))
            .unwrap_or(existing.country);
        let sticky = sticky.unwrap_or(existing.sticky);
        let cost_per_gb_cents = cost_per_gb_cents.unwrap_or(existing.cost_per_gb_cents);
        let now = chrono::Utc::now().to_rfc3339();
        let changed = db.with_conn(|conn| {
            conn.execute(
                "UPDATE proxy_providers SET name=?2, kind=?3, url=?4, username=?5,
                     password=?6, country=?7, sticky=?8, cost_per_gb_cents=?9,
                     status=?10, updated_at=?11 WHERE id=?1",
                rusqlite::params![
                    id.to_string(),
                    name,
                    kind.as_str(),
                    url,
                    username,
                    password,
                    country,
                    i64::from(sticky),
                    cost_per_gb_cents,
                    status.as_str(),
                    now
                ],
            )?;
            Ok(conn.changes() > 0)
        })?;
        Ok(if changed { Self::get(db, id)? } else { None })
    }

    /// Record a health-check result.
    pub fn record_health(
        db: &Db,
        id: LbapId,
        healthy: bool,
        latency_ms: i64,
    ) -> Result<(), StorageError> {
        let now = chrono::Utc::now().to_rfc3339();
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE proxy_providers SET status=?2, latency_ms=?3,
                     last_checked_at=?4, updated_at=?4 WHERE id=?1",
                rusqlite::params![
                    id.to_string(),
                    if healthy { "healthy" } else { "unhealthy" },
                    latency_ms,
                    now
                ],
            )?;
            Ok(())
        })
    }

    /// Delete a provider.
    pub fn delete(db: &Db, id: LbapId) -> Result<bool, StorageError> {
        let id = id.to_string();
        db.with_conn(|conn| {
            conn.execute("DELETE FROM proxy_providers WHERE id = ?1", [&id])?;
            Ok(conn.changes() > 0)
        })
    }
}
