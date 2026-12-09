//! M7-06 (ADR-061): OAuth2+PKCE connection rows per integration
//! provider. The rows carry ONLY connection state — access/refresh
//! tokens live in the sealed secrets vault, never on disk or the wire.

use crate::{Db, StorageError};
use rusqlite::OptionalExtension;

/// One provider's connection state.
#[derive(Debug, Clone)]
pub struct IntegrationRow {
    pub provider: String,
    /// `pending` (authorize issued, callback not yet consumed) |
    /// `connected` | `disconnected` (row retained for audit, no tokens).
    pub status: String,
    /// OAuth2 `state` (CSRF) — single-use, matched on callback.
    pub state: Option<String>,
    /// PKCE code_verifier — single-use, matched at token exchange.
    pub code_verifier: Option<String>,
    pub scopes: Option<String>,
    pub redirect_uri: Option<String>,
    /// RFC 3339 expiry of the access token (from expires_in).
    pub token_expires_at: Option<String>,
    pub updated_at: String,
}

fn row_to_integration(row: &rusqlite::Row<'_>) -> rusqlite::Result<IntegrationRow> {
    Ok(IntegrationRow {
        provider: row.get("provider")?,
        status: row.get("status")?,
        state: row.get("state")?,
        code_verifier: row.get("code_verifier")?,
        scopes: row.get("scopes")?,
        redirect_uri: row.get("redirect_uri")?,
        token_expires_at: row.get("token_expires_at")?,
        updated_at: row.get("updated_at")?,
    })
}

/// Registry for OAuth connections (M7-06, ADR-061).
pub struct IntegrationStore;

impl IntegrationStore {
    /// Record an issued authorization: pending, with the PKCE verifier
    /// and the CSRF state to verify on callback.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_pending(
        db: &Db,
        provider: &str,
        state: &str,
        code_verifier: &str,
        scopes: &str,
        redirect_uri: &str,
    ) -> Result<IntegrationRow, StorageError> {
        let now = chrono::Utc::now().to_rfc3339();
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO integrations
                     (provider, status, state, code_verifier, scopes, redirect_uri, updated_at)
                 VALUES (?1, 'pending', ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(provider) DO UPDATE SET
                     status='pending', state=?2, code_verifier=?3, scopes=?4,
                     redirect_uri=?5, token_expires_at=NULL, updated_at=?6",
                rusqlite::params![provider, state, code_verifier, scopes, redirect_uri, now],
            )?;
            Ok(())
        })?;
        Ok(Self::get(db, provider)?.expect("row just upserted"))
    }

    /// Fetch one provider's connection row.
    pub fn get(db: &Db, provider: &str) -> Result<Option<IntegrationRow>, StorageError> {
        db.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT * FROM integrations WHERE provider = ?1",
                    [provider],
                    row_to_integration,
                )
                .optional()?)
        })
    }

    /// Mark connected: the callback exchanged the code for tokens (the
    /// tokens themselves went straight into the vault).
    pub fn mark_connected(
        db: &Db,
        provider: &str,
        token_expires_at: &str,
    ) -> Result<(), StorageError> {
        let now = chrono::Utc::now().to_rfc3339();
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE integrations SET status='connected', token_expires_at=?2,
                     updated_at=?3 WHERE provider=?1",
                rusqlite::params![provider, token_expires_at, now],
            )?;
            Ok(())
        })
    }

    /// Mark disconnected (audit trail retained; tokens are wiped from
    /// the vault by the caller).
    pub fn mark_disconnected(db: &Db, provider: &str) -> Result<(), StorageError> {
        let now = chrono::Utc::now().to_rfc3339();
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE integrations SET status='disconnected', state=NULL,
                     code_verifier=NULL, token_expires_at=NULL, updated_at=?2
                 WHERE provider=?1",
                rusqlite::params![provider, now],
            )?;
            Ok(())
        })
    }

    /// Every connection row (settings page).
    pub fn list(db: &Db) -> Result<Vec<IntegrationRow>, StorageError> {
        db.with_conn(|conn| {
            let mut stmt = conn.prepare("SELECT * FROM integrations ORDER BY provider ASC")?;
            let rows = stmt
                .query_map([], row_to_integration)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }
}
