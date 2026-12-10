//! M11-02: the Studio provider registry — named model sources (LM
//! Studio, Unsloth Studio, Ollama, custom OpenAI/Anthropic endpoints)
//! the run composer selects per-run, with a REAL per-model
//! qualification probe. Rows live in SQLite; secrets (BYOK bearers)
//! are referenced by vault secret NAME, never stored in the row.

use crate::engine::{Db, StorageError};

/// One registered provider source.
#[derive(Debug, Clone)]
pub struct ProviderRow {
    pub id: String,
    pub name: String,
    /// lm_studio | unsloth | ollama | custom
    pub kind: String,
    pub base_url: String,
    /// openai | anthropic
    pub dialect: String,
    /// Model ids this source serves (from the last qualification or manual edit).
    pub model_ids: Vec<String>,
    /// Vault secret holding the BYOK bearer (None = keyless local source).
    pub vault_secret: Option<String>,
    pub qualified_at: Option<String>,
    /// Last qualification payload (reachable, models, latency, error).
    pub qualification: String,
    pub created_at: String,
    pub updated_at: String,
}

fn row_from(r: &rusqlite::Row<'_>) -> rusqlite::Result<ProviderRow> {
    let model_ids: String = r.get("model_ids")?;
    Ok(ProviderRow {
        id: r.get("id")?,
        name: r.get("name")?,
        kind: r.get("kind")?,
        base_url: r.get("base_url")?,
        dialect: r.get("dialect")?,
        model_ids: serde_json::from_str(&model_ids).unwrap_or_default(),
        vault_secret: r.get("vault_secret")?,
        qualified_at: r.get("qualified_at")?,
        qualification: r.get("qualification")?,
        created_at: r.get("created_at")?,
        updated_at: r.get("updated_at")?,
    })
}

pub struct ProviderRegistry;

/// Everything one registry row needs — a params struct keeps the
/// upsert call site readable (clippy too many_arguments).
#[derive(Debug, Clone)]
pub struct NewProvider<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub kind: &'a str,
    pub base_url: &'a str,
    pub dialect: &'a str,
    pub model_ids: &'a [String],
    pub vault_secret: Option<&'a str>,
}

impl ProviderRegistry {
    pub fn upsert(db: &Db, p: &NewProvider<'_>) -> Result<ProviderRow, StorageError> {
        let NewProvider {
            id,
            name,
            kind,
            base_url,
            dialect,
            model_ids,
            vault_secret,
        } = p;
        let now = chrono::Utc::now().to_rfc3339();
        let models = serde_json::to_string(model_ids)
            .map_err(|e| StorageError::Invariant(format!("model ids: {e}")))?;
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO provider_registry
                     (id, name, kind, base_url, dialect, model_ids, vault_secret,
                      created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)
                 ON CONFLICT(id) DO UPDATE SET
                     name = excluded.name, kind = excluded.kind,
                     base_url = excluded.base_url, dialect = excluded.dialect,
                     model_ids = excluded.model_ids,
                     vault_secret = excluded.vault_secret,
                     updated_at = excluded.updated_at",
                rusqlite::params![id, name, kind, base_url, dialect, models, vault_secret, now],
            )?;
            Ok(())
        })?;
        Self::get(db, id)?.ok_or_else(|| StorageError::Invariant("row missing after upsert".into()))
    }

    pub fn get(db: &Db, id: &str) -> Result<Option<ProviderRow>, StorageError> {
        db.with_conn(|conn| {
            let mut stmt = conn.prepare("SELECT * FROM provider_registry WHERE id = ?1")?;
            let row = stmt
                .query_row(rusqlite::params![id], row_from)
                .map(Some)
                .or_else(|e| match e {
                    rusqlite::Error::QueryReturnedNoRows => Ok(None),
                    other => Err(other),
                })?;
            Ok(row)
        })
    }

    pub fn list(db: &Db) -> Result<Vec<ProviderRow>, StorageError> {
        db.with_conn(|conn| {
            let mut stmt = conn.prepare("SELECT * FROM provider_registry ORDER BY created_at")?;
            let rows = stmt
                .query_map([], row_from)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    pub fn delete(db: &Db, id: &str) -> Result<bool, StorageError> {
        let n = db.with_conn(|conn| {
            Ok(conn.execute("DELETE FROM provider_registry WHERE id = ?1", [id])?)
        })?;
        Ok(n > 0)
    }

    /// Persist a qualification outcome (the probe result verbatim).
    pub fn record_qualification(
        db: &Db,
        id: &str,
        qualified_at: &str,
        qualification: &str,
        model_ids: &[String],
    ) -> Result<(), StorageError> {
        let models = serde_json::to_string(model_ids)
            .map_err(|e| StorageError::Invariant(format!("model ids: {e}")))?;
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE provider_registry SET qualified_at = ?2, qualification = ?3,
                     model_ids = ?4, updated_at = ?2 WHERE id = ?1",
                rusqlite::params![id, qualified_at, qualification, models],
            )?;
            Ok(())
        })
    }
}

/// Tiny operator-scoped config kv (M11-02): the local API key and
/// similar local settings. Values are read-through, never cached.
pub struct LocalConfig;

impl LocalConfig {
    pub fn get(db: &Db, key: &str) -> Result<Option<String>, StorageError> {
        db.with_conn(|conn| {
            let v: Option<String> = conn
                .query_row(
                    "SELECT value FROM local_config WHERE key = ?1",
                    [key],
                    |r| r.get(0),
                )
                .map(Some)
                .or_else(|e| match e {
                    rusqlite::Error::QueryReturnedNoRows => Ok(None),
                    other => Err(other),
                })?;
            Ok(v)
        })
    }

    pub fn set(db: &Db, key: &str, value: &str) -> Result<(), StorageError> {
        let now = chrono::Utc::now().to_rfc3339();
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO local_config (key, value, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value,
                     updated_at = excluded.updated_at",
                rusqlite::params![key, value, now],
            )?;
            Ok(())
        })
    }
}
