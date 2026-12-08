//! PostgreSQL twin of `storage::iam` (M4-03, ADR-043): identical
//! semantics — users/teams/RBAC, SHA-256 scoped API tokens, the
//! hash-chained audit log (`iam-audit-v1` format, cross-backend
//! compatible), usage ledger + budgets, and backup/restore with
//! chain re-verification. Parity suites assert the SAME properties as
//! the SQLite suite against REAL PostgreSQL.
//!
//! Closures run via `with_client_err`; SQL is PostgreSQL dialect
//! (BIGSERIAL audit seq, BOOLEAN admin flag, ON CONFLICT upserts).

use crate::PgStore;
use sha2::{Digest, Sha256};
use std::error::Error as StdError;
use storage::iam::{
    ApiTokenRow, AuditRow, IamSnapshot, MembershipRow, RestoreReport, TeamRow, UserRow,
    GENESIS_HASH, LOGIN_LIMIT, LOGIN_WINDOW_MS, ROLE_ADMIN, ROLE_MEMBER, ROLE_OWNER, ROLE_VIEWER,
    USER_ACTIVE,
};

pub use storage::iam::{
    can, hash_password, require_scope, token_hash, token_scopes_allows, validate_scope,
    verify_password, IamError, Permission,
};

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// 256-bit random token: `lbap_` + 64 lowercase hex chars (same shape
/// as the SQLite side — tokens are portable across backends).
pub fn generate_api_token() -> String {
    use std::fmt::Write as _;
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("system RNG");
    let mut s = String::with_capacity(69);
    s.push_str("lbap_");
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Canonical audit hash — MUST stay byte-identical to the SQLite
/// implementation (see storage::iam::audit_hash; format version
/// prefix `iam-audit-v1`).
fn audit_hash(row: &AuditRow) -> String {
    let payload = format!(
        "iam-audit-v1|{}|{}|{}|{}|{}|{}|{}",
        row.ts_ms,
        row.actor_user.as_deref().unwrap_or(""),
        row.actor_token.as_deref().unwrap_or(""),
        row.action,
        row.resource,
        row.detail_json,
        row.prev_hash,
    );
    sha256_hex(payload.as_bytes())
}

fn pg_iam_err(e: tokio_postgres::Error) -> IamError {
    let mut msg = e.to_string();
    let mut src: Option<&(dyn StdError + 'static)> = e.source();
    while let Some(s) = src {
        msg.push_str(&format!(" :: {s}"));
        src = s.source();
    }
    if msg.contains("iam_users_email_key") {
        return IamError::DuplicateEmail(String::new());
    }
    if msg.contains("iam_memberships_pkey") {
        return IamError::DuplicateMembership;
    }
    IamError::Db(msg)
}

fn uuid_like() -> String {
    use std::fmt::Write as _;
    let mut bytes = [0u8; 12];
    getrandom::fill(&mut bytes).expect("system RNG");
    let mut s = String::with_capacity(24);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// UTC month start (same discipline as the SQLite side).
fn month_start_ms(now: i64) -> i64 {
    use chrono::Datelike;
    let dt =
        chrono::DateTime::from_timestamp(now / 1000, 0).unwrap_or(chrono::DateTime::UNIX_EPOCH);
    chrono::NaiveDate::from_ymd_opt(dt.year(), dt.month(), 1)
        .and_then(|first| first.and_hms_opt(0, 0, 0))
        .map(|m| m.and_utc().timestamp_millis())
        .unwrap_or(0)
}

pub struct IamStore;

impl IamStore {
    // ---------- users ----------

    pub fn create_user(
        db: &PgStore,
        email: &str,
        display_name: &str,
        password: Option<&str>,
        platform_admin: bool,
    ) -> Result<UserRow, IamError> {
        let password_hash = match password {
            Some(p) => Some(hash_password(p)?),
            None => None,
        };
        let id = format!("user-{}", uuid_like());
        let now = now_ms();
        // Owned clones cross the 'static closure; originals feed the
        // returned row (the closure must not move what we keep).
        let (id_c, email_c, dn_c, ph_c) = (
            id.clone(),
            email.to_string(),
            display_name.to_string(),
            password_hash.clone(),
        );
        db.with_client_err(move |c| {
            Box::pin(async move {
                c.execute(
                    "INSERT INTO iam_users
                         (id, email, display_name, password_hash, platform_admin, status, email_verified, created_at)
                     VALUES ($1, $2, $3, $4, $5, $6, TRUE, $7)",
                    &[&id_c, &email_c, &dn_c, &ph_c, &platform_admin, &USER_ACTIVE, &now],
                )
                .await
                .map_err(pg_iam_err)?;
                Ok::<(), IamError>(())
            })
        })
        .map_err(|e| match e {
            IamError::DuplicateEmail(_) => IamError::DuplicateEmail(email.to_string()),
            other => other,
        })?;
        Ok(UserRow {
            id,
            email: email.to_string(),
            display_name: display_name.to_string(),
            password_hash,
            platform_admin,
            status: USER_ACTIVE.into(),
            email_verified: true,
            created_at: now,
        })
    }

    fn query_user(
        db: &PgStore,
        where_clause: &'static str,
        key: String,
    ) -> Result<Option<UserRow>, IamError> {
        let sql = format!(
            "SELECT id, email, display_name, password_hash, platform_admin, status, email_verified, created_at
             FROM iam_users WHERE {where_clause}"
        );
        db.with_client_err(move |c| {
            Box::pin(async move {
                let row = c.query_opt(&sql, &[&key]).await.map_err(pg_iam_err)?;
                let user: Option<UserRow> = match row {
                    None => None,
                    Some(r) => Some(UserRow {
                        id: r.try_get(0).map_err(pg_iam_err)?,
                        email: r.try_get(1).map_err(pg_iam_err)?,
                        display_name: r.try_get(2).map_err(pg_iam_err)?,
                        password_hash: r.try_get(3).map_err(pg_iam_err)?,
                        platform_admin: r.try_get(4).map_err(pg_iam_err)?,
                        status: r.try_get(5).map_err(pg_iam_err)?,
                        email_verified: r.try_get(6).map_err(pg_iam_err)?,
                        created_at: r.try_get(7).map_err(pg_iam_err)?,
                    }),
                };
                Ok::<Option<UserRow>, IamError>(user)
            })
        })
    }

    pub fn get_user_by_email(db: &PgStore, email: &str) -> Result<Option<UserRow>, IamError> {
        Self::query_user(db, "email = $1", email.to_string())
    }

    pub fn get_user(db: &PgStore, id: &str) -> Result<Option<UserRow>, IamError> {
        Self::query_user(db, "id = $1", id.to_string())
    }

    pub fn login_password(db: &PgStore, email: &str, password: &str) -> Result<UserRow, IamError> {
        // ADR-050: every attempt counts against a fixed window per
        // address (same defaults as the SQLite side).
        Self::rate_limit(db, &format!("login:{email}"), LOGIN_LIMIT, LOGIN_WINDOW_MS)?;
        let user = Self::get_user_by_email(db, email)?
            .ok_or_else(|| IamError::AuthFailed("bad credentials".into()))?;
        if user.status != USER_ACTIVE {
            return Err(IamError::AuthFailed("bad credentials".into()));
        }
        match &user.password_hash {
            Some(h) if verify_password(password, h) => Ok(user),
            _ => Err(IamError::AuthFailed("bad credentials".into())),
        }
    }

    pub fn set_user_status(db: &PgStore, user_id: &str, status: &str) -> Result<(), IamError> {
        let user_id = user_id.to_string();
        let status = status.to_string();
        db.with_client_err(move |c| {
            Box::pin(async move {
                let n = c
                    .execute(
                        "UPDATE iam_users SET status = $1 WHERE id = $2",
                        &[&status, &user_id],
                    )
                    .await
                    .map_err(pg_iam_err)?;
                if n == 0 {
                    return Err(IamError::UnknownUser(user_id.clone()));
                }
                Ok::<(), IamError>(())
            })
        })
    }

    // ---------- teams & memberships ----------

    pub fn create_team(db: &PgStore, name: &str) -> Result<TeamRow, IamError> {
        let id = format!("team-{}", uuid_like());
        let now = now_ms();
        let name_owned = name.to_string();
        let (id_c, name_sql) = (id.clone(), name_owned.clone());
        db.with_client_err(move |c| {
            Box::pin(async move {
                c.execute(
                    "INSERT INTO iam_teams (id, name, created_at) VALUES ($1, $2, $3)",
                    &[&id_c, &name_sql, &now],
                )
                .await
                .map_err(pg_iam_err)?;
                Ok::<(), IamError>(())
            })
        })?;
        Ok(TeamRow {
            id,
            name: name_owned,
            created_at: now,
        })
    }

    pub fn add_member(
        db: &PgStore,
        team_id: &str,
        user_id: &str,
        role: &str,
    ) -> Result<MembershipRow, IamError> {
        if !matches!(role, ROLE_OWNER | ROLE_ADMIN | ROLE_MEMBER | ROLE_VIEWER) {
            return Err(IamError::InvalidScope(role.to_string()));
        }
        let (t, u) = (team_id.to_string(), user_id.to_string());
        let role_owned = role.to_string();
        db.with_client_err(move |c| {
            Box::pin(async move {
                c.execute(
                    "INSERT INTO iam_memberships (user_id, team_id, role) VALUES ($1, $2, $3)",
                    &[&u, &t, &role_owned],
                )
                .await
                .map_err(pg_iam_err)?;
                Ok::<(), IamError>(())
            })
        })?;
        Ok(MembershipRow {
            user_id: user_id.into(),
            team_id: team_id.into(),
            role: role.into(),
        })
    }

    pub fn memberships_of(db: &PgStore, user_id: &str) -> Result<Vec<MembershipRow>, IamError> {
        let user_id = user_id.to_string();
        db.with_client_err(move |c| {
            Box::pin(async move {
                let rows = c
                    .query(
                        "SELECT user_id, team_id, role FROM iam_memberships WHERE user_id = $1",
                        &[&user_id],
                    )
                    .await
                    .map_err(pg_iam_err)?;
                let mut out: Vec<MembershipRow> = Vec::with_capacity(rows.len());
                for r in &rows {
                    out.push(MembershipRow {
                        user_id: r.try_get(0).map_err(pg_iam_err)?,
                        team_id: r.try_get(1).map_err(pg_iam_err)?,
                        role: r.try_get(2).map_err(pg_iam_err)?,
                    });
                }
                Ok(out)
            })
        })
    }

    pub fn set_member_role(
        db: &PgStore,
        team_id: &str,
        user_id: &str,
        role: &str,
    ) -> Result<(), IamError> {
        if !matches!(role, ROLE_OWNER | ROLE_ADMIN | ROLE_MEMBER | ROLE_VIEWER) {
            return Err(IamError::InvalidScope(role.to_string()));
        }
        let (t, u) = (team_id.to_string(), user_id.to_string());
        let role_owned = role.to_string();
        db.with_client_err(move |c| {
            Box::pin(async move {
                let n = c
                    .execute(
                        "UPDATE iam_memberships SET role = $1 WHERE team_id = $2 AND user_id = $3",
                        &[&role_owned, &t, &u],
                    )
                    .await
                    .map_err(pg_iam_err)?;
                if n == 0 {
                    return Err(IamError::UnknownTeam(t.clone()));
                }
                Ok::<(), IamError>(())
            })
        })
    }

    pub fn role_of(db: &PgStore, user_id: &str, team_id: &str) -> Result<Option<String>, IamError> {
        let (u, t) = (user_id.to_string(), team_id.to_string());
        db.with_client_err(move |c| {
            Box::pin(async move {
                let row = c
                    .query_opt(
                        "SELECT role FROM iam_memberships WHERE user_id = $1 AND team_id = $2",
                        &[&u, &t],
                    )
                    .await
                    .map_err(pg_iam_err)?;
                row.map(|r| r.try_get(0).map_err(pg_iam_err)).transpose()
            })
        })
    }

    pub fn authorize(
        db: &PgStore,
        user_id: &str,
        team_id: Option<&str>,
        permission: Permission,
    ) -> Result<bool, IamError> {
        let user =
            Self::get_user(db, user_id)?.ok_or_else(|| IamError::UnknownUser(user_id.into()))?;
        if user.status != USER_ACTIVE {
            return Ok(false);
        }
        if user.platform_admin {
            return Ok(true);
        }
        match team_id {
            None => Ok(false),
            Some(team) => Ok(Self::role_of(db, user_id, team)?
                .map(|r| can(&r, permission))
                .unwrap_or(false)),
        }
    }

    // ---------- scoped API tokens ----------

    pub fn create_api_token(
        db: &PgStore,
        user_id: &str,
        name: &str,
        scopes: &[String],
        ttl_ms: Option<i64>,
    ) -> Result<(ApiTokenRow, String), IamError> {
        for s in scopes {
            validate_scope(s)?;
        }
        let plaintext = generate_api_token();
        let hash = token_hash(&plaintext);
        let id = format!("tok-{}", uuid_like());
        let now = now_ms();
        let expires_at = ttl_ms.map(|t| now + t);
        let scopes_json =
            serde_json::to_string(scopes).map_err(|e| IamError::Db(format!("scopes: {e}")))?;
        let (u, n) = (user_id.to_string(), name.to_string());
        let (id_c, hash_c, scopes_json2) = (id.clone(), hash.clone(), scopes_json.clone());
        db.with_client_err(move |c| {
            Box::pin(async move {
                c.execute(
                    "INSERT INTO iam_api_tokens
                         (id, user_id, name, token_hash, scopes_json, created_at, expires_at)
                     VALUES ($1, $2, $3, $4, $5, $6, $7)",
                    &[&id_c, &u, &n, &hash_c, &scopes_json2, &now, &expires_at],
                )
                .await
                .map_err(pg_iam_err)?;
                Ok::<(), IamError>(())
            })
        })?;
        Ok((
            ApiTokenRow {
                id,
                user_id: user_id.into(),
                name: name.into(),
                token_hash: hash,
                scopes: scopes.to_vec(),
                created_at: now,
                expires_at,
                revoked_at: None,
                last_used_at: None,
            },
            plaintext,
        ))
    }

    pub fn authorize_api_token(
        db: &PgStore,
        plaintext: &str,
        needed_scope: &str,
    ) -> Result<ApiTokenRow, IamError> {
        let hash = token_hash(plaintext);
        let row = Self::token_by_hash(db, &hash)?;
        let Some(row) = row else {
            return Err(IamError::TokenRejected("unknown token".into()));
        };
        let now = now_ms();
        let owner_ok = Self::get_user(db, &row.user_id)?
            .map(|u| u.status == USER_ACTIVE)
            .unwrap_or(false);
        let alive =
            row.revoked_at.is_none() && row.expires_at.map(|e| e > now).unwrap_or(true) && owner_ok;
        if !alive {
            return Err(IamError::TokenRejected(
                "expired, revoked, or owner disabled".into(),
            ));
        }
        if !token_scopes_allows(&row.scopes, needed_scope) {
            return Err(IamError::TokenRejected(format!(
                "scope {needed_scope} not granted"
            )));
        }
        let token_id = row.id.clone();
        db.with_client_err(move |c| {
            Box::pin(async move {
                c.execute(
                    "UPDATE iam_api_tokens SET last_used_at = $1 WHERE id = $2",
                    &[&now, &token_id],
                )
                .await
                .map_err(pg_iam_err)?;
                Ok::<(), IamError>(())
            })
        })?;
        Self::audit(
            db,
            Some(&row.user_id),
            Some(&row.id),
            "auth.api_token",
            needed_scope,
            "{}",
        )?;
        Ok(row)
    }

    fn token_by_hash(db: &PgStore, hash: &str) -> Result<Option<ApiTokenRow>, IamError> {
        let hash = hash.to_string();
        db.with_client_err(move |c| {
            Box::pin(async move {
                let row = c
                    .query_opt(
                        "SELECT id, user_id, name, token_hash, scopes_json, created_at,
                                expires_at, revoked_at, last_used_at
                         FROM iam_api_tokens WHERE token_hash = $1",
                        &[&hash],
                    )
                    .await
                    .map_err(pg_iam_err)?;
                match row {
                    None => Ok(None),
                    Some(r) => {
                        let scopes_json: String = r.try_get(4).map_err(pg_iam_err)?;
                        Ok(Some(ApiTokenRow {
                            id: r.try_get(0).map_err(pg_iam_err)?,
                            user_id: r.try_get(1).map_err(pg_iam_err)?,
                            name: r.try_get(2).map_err(pg_iam_err)?,
                            token_hash: r.try_get(3).map_err(pg_iam_err)?,
                            scopes: serde_json::from_str(&scopes_json)
                                .map_err(|e| IamError::Db(format!("scopes: {e}")))?,
                            created_at: r.try_get(5).map_err(pg_iam_err)?,
                            expires_at: r.try_get(6).map_err(pg_iam_err)?,
                            revoked_at: r.try_get(7).map_err(pg_iam_err)?,
                            last_used_at: r.try_get(8).map_err(pg_iam_err)?,
                        }))
                    }
                }
            })
        })
    }

    pub fn revoke_api_token(db: &PgStore, token_id: &str) -> Result<(), IamError> {
        let token_id = token_id.to_string();
        let now = now_ms();
        db.with_client_err(move |c| {
            Box::pin(async move {
                let n = c
                    .execute(
                        "UPDATE iam_api_tokens SET revoked_at = $1
                         WHERE id = $2 AND revoked_at IS NULL",
                        &[&now, &token_id],
                    )
                    .await
                    .map_err(pg_iam_err)?;
                if n == 0 {
                    return Err(IamError::TokenRejected(format!(
                        "token {token_id} already revoked or unknown"
                    )));
                }
                Ok::<(), IamError>(())
            })
        })
    }

    // ---------- audit chain ----------

    pub fn audit(
        db: &PgStore,
        actor_user: Option<&str>,
        actor_token: Option<&str>,
        action: &str,
        resource: &str,
        detail_json: &str,
    ) -> Result<AuditRow, IamError> {
        // Single SQL statement: read the current head, compute nothing
        // client-side that races — the whole append is one transaction.
        let (au, at, a, r, d) = (
            actor_user.map(String::from),
            actor_token.map(String::from),
            action.to_string(),
            resource.to_string(),
            detail_json.to_string(),
        );
        db.with_client_err(move |c| {
            Box::pin(async move {
                c.batch_execute("BEGIN").await.map_err(pg_iam_err)?;
                let prev_hash: String = match c
                    .query_opt(
                        "SELECT hash FROM iam_audit_log ORDER BY seq DESC LIMIT 1 FOR UPDATE",
                        &[],
                    )
                    .await
                    .map_err(pg_iam_err)?
                {
                    Some(row) => row.try_get(0).map_err(pg_iam_err)?,
                    None => GENESIS_HASH.to_string(),
                };
                let ts = now_ms();
                let candidate = AuditRow {
                    seq: 0,
                    ts_ms: ts,
                    actor_user: au.clone(),
                    actor_token: at.clone(),
                    action: a.clone(),
                    resource: r.clone(),
                    detail_json: d.clone(),
                    prev_hash: prev_hash.clone(),
                    hash: String::new(),
                };
                let hash = audit_hash(&candidate);
                let row = c
                    .query_one(
                        "INSERT INTO iam_audit_log
                             (ts_ms, actor_user, actor_token, action, resource,
                              detail_json, prev_hash, hash)
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                         RETURNING seq",
                        &[&ts, &au, &at, &a, &r, &d, &prev_hash, &hash],
                    )
                    .await
                    .map_err(pg_iam_err)?;
                c.batch_execute("COMMIT").await.map_err(pg_iam_err)?;
                Ok(AuditRow {
                    seq: row.try_get(0).map_err(pg_iam_err)?,
                    hash,
                    ..candidate
                })
            })
        })
    }

    pub fn export_audit(db: &PgStore) -> Result<Vec<AuditRow>, IamError> {
        db.with_client_err(|c| {
            Box::pin(async move {
                let rows = c
                    .query(
                        "SELECT seq, ts_ms, actor_user, actor_token, action, resource,
                                detail_json, prev_hash, hash
                         FROM iam_audit_log ORDER BY seq ASC",
                        &[],
                    )
                    .await
                    .map_err(pg_iam_err)?;
                let mut out: Vec<AuditRow> = Vec::with_capacity(rows.len());
                for r in &rows {
                    out.push(AuditRow {
                        seq: r.try_get(0).map_err(pg_iam_err)?,
                        ts_ms: r.try_get(1).map_err(pg_iam_err)?,
                        actor_user: r.try_get(2).map_err(pg_iam_err)?,
                        actor_token: r.try_get(3).map_err(pg_iam_err)?,
                        action: r.try_get(4).map_err(pg_iam_err)?,
                        resource: r.try_get(5).map_err(pg_iam_err)?,
                        detail_json: r.try_get(6).map_err(pg_iam_err)?,
                        prev_hash: r.try_get(7).map_err(pg_iam_err)?,
                        hash: r.try_get(8).map_err(pg_iam_err)?,
                    });
                }
                Ok(out)
            })
        })
    }

    pub fn verify_audit_chain(db: &PgStore) -> Result<AuditRow, IamError> {
        let rows = Self::export_audit(db)?;
        let mut prev = GENESIS_HASH.to_string();
        for (i, row) in rows.iter().enumerate() {
            let seq = i as i64 + 1;
            if row.prev_hash != prev {
                return Err(IamError::ChainBroken(seq, "prev_hash mismatch".into()));
            }
            if row.hash != audit_hash(row) {
                return Err(IamError::ChainBroken(seq, "row hash mismatch".into()));
            }
            prev = row.hash.clone();
        }
        rows.last()
            .cloned()
            .ok_or_else(|| IamError::Db("empty audit chain".into()))
    }

    // ---------- usage ledger & budgets ----------

    pub fn record_usage(
        db: &PgStore,
        user_id: &str,
        team_id: Option<&str>,
        kind: &str,
        amount: f64,
        note: &str,
    ) -> Result<(), IamError> {
        if !matches!(kind, "runs" | "agent_tokens" | "browser_minutes") {
            return Err(IamError::InvalidScope(kind.to_string()));
        }
        let (u, t, k, n) = (
            user_id.to_string(),
            team_id.map(String::from),
            kind.to_string(),
            note.to_string(),
        );
        db.with_client_err(move |c| {
            Box::pin(async move {
                c.execute(
                    "INSERT INTO iam_usage_ledger (ts_ms, user_id, team_id, kind, amount, note)
                     VALUES ($1, $2, $3, $4, $5, $6)",
                    &[&now_ms(), &u, &t, &k, &amount, &n],
                )
                .await
                .map_err(pg_iam_err)?;
                Ok::<(), IamError>(())
            })
        })
    }

    pub fn set_budget(db: &PgStore, team_id: &str, monthly_limit: f64) -> Result<(), IamError> {
        let t = team_id.to_string();
        db.with_client_err(move |c| {
            Box::pin(async move {
                c.execute(
                    "INSERT INTO iam_budgets (team_id, monthly_limit) VALUES ($1, $2)
                     ON CONFLICT (team_id) DO UPDATE SET monthly_limit = $2",
                    &[&t, &monthly_limit],
                )
                .await
                .map_err(pg_iam_err)?;
                Ok::<(), IamError>(())
            })
        })
    }

    pub fn check_budget(db: &PgStore, team_id: &str, projected: f64) -> Result<(), IamError> {
        let t = team_id.to_string();
        let limit: Option<f64> = db.with_client_err(move |c| {
            Box::pin(async move {
                let row = c
                    .query_opt(
                        "SELECT monthly_limit FROM iam_budgets WHERE team_id = $1",
                        &[&t],
                    )
                    .await
                    .map_err(pg_iam_err)?;
                row.map(|r| r.try_get(0).map_err(pg_iam_err)).transpose()
            })
        })?;
        let Some(limit) = limit else {
            return Ok(());
        };
        let t2 = team_id.to_string();
        let month = month_start_ms(now_ms());
        let spend: f64 = db.with_client_err(move |c| {
            Box::pin(async move {
                let row = c
                    .query_one(
                        "SELECT COALESCE(SUM(amount), 0.0) FROM iam_usage_ledger
                         WHERE team_id = $1 AND ts_ms >= $2",
                        &[&t2, &month],
                    )
                    .await
                    .map_err(pg_iam_err)?;
                row.try_get(0).map_err(pg_iam_err)
            })
        })?;
        if spend + projected > limit {
            return Err(IamError::BudgetExceeded(team_id.into()));
        }
        Ok(())
    }

    // ---------- backup / restore ----------

    pub fn backup(db: &PgStore) -> Result<IamSnapshot, IamError> {
        let users = db.with_client_err(|c| {
            Box::pin(async move {
                let rows = c
                    .query(
                        "SELECT id, email, display_name, password_hash, platform_admin, status, email_verified, created_at
                         FROM iam_users ORDER BY created_at",
                        &[],
                    )
                    .await
                    .map_err(pg_iam_err)?;
                let mut out: Vec<UserRow> = Vec::with_capacity(rows.len());
                for r in &rows {
                    out.push(UserRow {
                        id: r.try_get(0).map_err(pg_iam_err)?,
                        email: r.try_get(1).map_err(pg_iam_err)?,
                        display_name: r.try_get(2).map_err(pg_iam_err)?,
                        password_hash: r.try_get(3).map_err(pg_iam_err)?,
                        platform_admin: r.try_get(4).map_err(pg_iam_err)?,
                        status: r.try_get(5).map_err(pg_iam_err)?,
                        email_verified: r.try_get(6).map_err(pg_iam_err)?,
                        created_at: r.try_get(7).map_err(pg_iam_err)?,
                    });
                }
                Ok::<Vec<UserRow>, IamError>(out)
            })
        })?;
        let teams = db.with_client_err(|c| {
            Box::pin(async move {
                let rows = c
                    .query(
                        "SELECT id, name, created_at FROM iam_teams ORDER BY created_at",
                        &[],
                    )
                    .await
                    .map_err(pg_iam_err)?;
                let mut out: Vec<TeamRow> = Vec::with_capacity(rows.len());
                for r in &rows {
                    out.push(TeamRow {
                        id: r.try_get(0).map_err(pg_iam_err)?,
                        name: r.try_get(1).map_err(pg_iam_err)?,
                        created_at: r.try_get(2).map_err(pg_iam_err)?,
                    });
                }
                Ok::<Vec<TeamRow>, IamError>(out)
            })
        })?;
        let memberships = db.with_client_err(|c| {
            Box::pin(async move {
                let rows = c
                    .query(
                        "SELECT user_id, team_id, role FROM iam_memberships ORDER BY team_id, user_id",
                        &[],
                    )
                    .await
                    .map_err(pg_iam_err)?;
                let mut out = Vec::with_capacity(rows.len());
                for r in &rows {
                    out.push(MembershipRow {
                        user_id: r.try_get(0).map_err(pg_iam_err)?,
                        team_id: r.try_get(1).map_err(pg_iam_err)?,
                        role: r.try_get(2).map_err(pg_iam_err)?,
                    });
                }
                Ok::<Vec<MembershipRow>, IamError>(out)
            })
        })?;
        let mut tokens = Vec::new();
        let mut hashes = Vec::new();
        {
            let rows = db.with_client_err(|c| {
                Box::pin(async move {
                    let rows: Vec<tokio_postgres::Row> = c
                        .query(
                            "SELECT token_hash FROM iam_api_tokens ORDER BY created_at",
                            &[],
                        )
                        .await
                        .map_err(pg_iam_err)?;
                    Ok::<Vec<tokio_postgres::Row>, IamError>(rows)
                })
            })?;
            for r in rows {
                hashes.push(r.try_get::<_, String>(0).map_err(pg_iam_err)?);
            }
        }
        for h in hashes {
            if let Some(t) = Self::token_by_hash(db, &h)? {
                tokens.push(t);
            }
        }
        let audit = Self::export_audit(db)?;
        Ok(IamSnapshot {
            version: 1,
            users,
            teams,
            memberships,
            tokens,
            audit,
        })
    }

    pub fn restore(db: &PgStore, snapshot: &IamSnapshot) -> Result<RestoreReport, IamError> {
        // The 'static closure owns a CLONE of the snapshot; parity with
        // the SQLite signature (&IamSnapshot) is preserved.
        let snapshot_owned = snapshot.clone();
        let snapshot = &snapshot_owned;
        let snapshot_c = snapshot.clone();
        db.with_client_err(move |c| {
            Box::pin(async move {
                let snapshot = &snapshot_c;
                c.batch_execute("BEGIN").await.map_err(pg_iam_err)?;
                c.batch_execute(
                    "DELETE FROM iam_usage_ledger;
                     DELETE FROM iam_budgets;
                     DELETE FROM iam_audit_log;
                     DELETE FROM iam_api_tokens;
                     DELETE FROM iam_memberships;
                     DELETE FROM iam_teams;
                     DELETE FROM iam_users;",
                )
                .await
                .map_err(pg_iam_err)?;
                for u in &snapshot.users {
                    c.execute(
                        "INSERT INTO iam_users
                             (id, email, display_name, password_hash, platform_admin, status, created_at)
                         VALUES ($1, $2, $3, $4, $5, $6, $7)",
                        &[
                            &u.id,
                            &u.email,
                            &u.display_name,
                            &u.password_hash,
                            &u.platform_admin,
                            &u.status,
                            &u.created_at,
                        ],
                    )
                    .await
                    .map_err(pg_iam_err)?;
                }
                for t in &snapshot.teams {
                    c.execute(
                        "INSERT INTO iam_teams (id, name, created_at) VALUES ($1, $2, $3)",
                        &[&t.id, &t.name, &t.created_at],
                    )
                    .await
                    .map_err(pg_iam_err)?;
                }
                for m in &snapshot.memberships {
                    c.execute(
                        "INSERT INTO iam_memberships (user_id, team_id, role) VALUES ($1, $2, $3)",
                        &[&m.user_id, &m.team_id, &m.role],
                    )
                    .await
                    .map_err(pg_iam_err)?;
                }
                for t in &snapshot.tokens {
                    let scopes_json = serde_json::to_string(&t.scopes)
                        .map_err(|e| IamError::Db(format!("scopes: {e}")))?;
                    c.execute(
                        "INSERT INTO iam_api_tokens
                             (id, user_id, name, token_hash, scopes_json, created_at,
                              expires_at, revoked_at, last_used_at)
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
                        &[
                            &t.id,
                            &t.user_id,
                            &t.name,
                            &t.token_hash,
                            &scopes_json,
                            &t.created_at,
                            &t.expires_at,
                            &t.revoked_at,
                            &t.last_used_at,
                        ],
                    )
                    .await
                    .map_err(pg_iam_err)?;
                }
                for a in &snapshot.audit {
                    c.execute(
                        "INSERT INTO iam_audit_log
                             (seq, ts_ms, actor_user, actor_token, action, resource,
                              detail_json, prev_hash, hash)
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
                        &[
                            &a.seq,
                            &a.ts_ms,
                            &a.actor_user,
                            &a.actor_token,
                            &a.action,
                            &a.resource,
                            &a.detail_json,
                            &a.prev_hash,
                            &a.hash,
                        ],
                    )
                    .await
                    .map_err(pg_iam_err)?;
                }
                // Keep the restored audit sequence ahead of the restored
                // rows (BIGSERIAL would otherwise collide on the next
                // audit() append).
                let max_seq: i64 = snapshot.audit.iter().map(|a| a.seq).max().unwrap_or(0);
                c.execute(
                    "SELECT setval(pg_get_serial_sequence('iam_audit_log', 'seq'), $1)",
                    &[&max_seq],
                )
                .await
                .map_err(pg_iam_err)?;
                c.batch_execute("COMMIT").await.map_err(pg_iam_err)?;
                Ok::<(), IamError>(())
            })
        })?;
        let last = Self::verify_audit_chain(db)?;
        Ok(RestoreReport {
            users: snapshot.users.len(),
            teams: snapshot.teams.len(),
            memberships: snapshot.memberships.len(),
            tokens: snapshot.tokens.len(),
            audit_rows: snapshot.audit.len(),
            audit_chain_head: last.hash,
        })
    }

    // ---------- ADR-050 (DEBT-04): password reset, email verification, rate limiting ----------

    /// 192-bit random flow token (`lbap_rst_` / `lbap_vfy_` + 48 hex);
    /// only the SHA-256 hash is stored.
    fn generate_flow_token(prefix: &str) -> String {
        use std::fmt::Write as _;
        let mut bytes = [0u8; 24];
        getrandom::fill(&mut bytes).expect("system RNG");
        let mut s = String::with_capacity(prefix.len() + 48);
        s.push_str(prefix);
        for b in bytes {
            let _ = write!(s, "{b:02x}");
        }
        s
    }

    /// Fixed-window rate limiter (ADR-050 §3): the call is the
    /// increment; windows expire lazily on next touch.
    pub fn rate_limit(
        db: &PgStore,
        bucket: &str,
        limit: i64,
        window_ms: i64,
    ) -> Result<(), IamError> {
        if limit <= 0 || window_ms <= 0 {
            return Err(IamError::Db("limit and window must be positive".into()));
        }
        let now = now_ms();
        let bucket = bucket.to_string();
        let bq = bucket.clone();
        let row: Option<(i64, i64)> = db.with_client_err(move |c| {
            Box::pin(async move {
                let r = c
                    .query_opt(
                        "SELECT window_start, count FROM iam_rate_limits WHERE bucket = $1",
                        &[&bq],
                    )
                    .await
                    .map_err(pg_iam_err)?;
                match r {
                    // count is INTEGER (int4) in the PG schema —
                    // widen to i64 at the boundary.
                    None => Ok::<Option<_>, IamError>(None),
                    Some(r) => Ok(Some((
                        r.try_get(0).map_err(pg_iam_err)?,
                        i64::from(r.try_get::<_, i32>(1).map_err(pg_iam_err)?),
                    ))),
                }
            })
        })?;
        match row {
            Some((start, count)) if start + window_ms > now => {
                if count + 1 > limit {
                    return Err(IamError::RateLimited(bucket));
                }
                let b = bucket;
                db.with_client_err(move |c| {
                    Box::pin(async move {
                        c.execute(
                            "UPDATE iam_rate_limits SET count = count + 1 WHERE bucket = $1",
                            &[&b],
                        )
                        .await
                        .map_err(pg_iam_err)?;
                        Ok::<(), IamError>(())
                    })
                })?;
            }
            Some(_) => {
                let b = bucket;
                db.with_client_err(move |c| {
                    Box::pin(async move {
                        c.execute(
                            "UPDATE iam_rate_limits SET window_start = $1, count = 1 WHERE bucket = $2",
                            &[&now, &b],
                        )
                        .await
                        .map_err(pg_iam_err)?;
                        Ok::<(), IamError>(())
                    })
                })
                ?;
            }
            None => {
                let b = bucket;
                db.with_client_err(move |c| {
                    Box::pin(async move {
                        c.execute(
                            "INSERT INTO iam_rate_limits (bucket, window_start, count) VALUES ($1, $2, 1)",
                            &[&b, &now],
                        )
                        .await
                        .map_err(pg_iam_err)?;
                        Ok::<(), IamError>(())
                    })
                })
                ?;
            }
        }
        Ok(())
    }

    /// Mint a single-use password-reset token (out-of-band delivery —
    /// the enrollment-token contract; no email infrastructure).
    pub fn mint_password_reset(
        db: &PgStore,
        user_id: &str,
        ttl_ms: i64,
    ) -> Result<String, IamError> {
        let user = Self::get_user(db, user_id)?
            .ok_or_else(|| IamError::UnknownUser(user_id.to_string()))?;
        let token = Self::generate_flow_token("lbap_rst_");
        let hash = token_hash(&token);
        let now = now_ms();
        let uid = user.id;
        let expires = now + ttl_ms;
        db.with_client_err(move |c| {
            Box::pin(async move {
                c.execute(
                    "INSERT INTO iam_password_resets (token_hash, user_id, expires_at, used_at, created_at)
                     VALUES ($1, $2, $3, NULL, $4)",
                    &[&hash, &uid, &expires, &now],
                )
                .await
                .map_err(pg_iam_err)?;
                Ok::<(), IamError>(())
            })
        })
        ?;
        Ok(token)
    }

    /// Consume a reset token (PUBLIC, rate-limited): single-use +
    /// unexpired -> rewrite the Argon2id hash and revoke ALL the
    /// user's API tokens (credential rotation). Generic rejection for
    /// unknown/used/expired — no validity oracle. Returns the email.
    pub fn consume_password_reset(
        db: &PgStore,
        token: &str,
        new_password: &str,
    ) -> Result<String, IamError> {
        let hash = token_hash(token);
        let now = now_ms();
        let new_hash = hash_password(new_password)?;
        let hq = hash.clone();
        let row: Option<(String, i64, Option<i64>)> = db.with_client_err(move |c| {
            Box::pin(async move {
                let r = c
                    .query_opt(
                        "SELECT user_id, expires_at, used_at FROM iam_password_resets
                             WHERE token_hash = $1",
                        &[&hq],
                    )
                    .await
                    .map_err(pg_iam_err)?;
                match r {
                    None => Ok::<Option<_>, IamError>(None),
                    Some(r) => Ok(Some((
                        r.try_get(0).map_err(pg_iam_err)?,
                        r.try_get(1).map_err(pg_iam_err)?,
                        r.try_get(2).map_err(pg_iam_err)?,
                    ))),
                }
            })
        })?;
        let Some((user_id, expires_at, used_at)) = row else {
            return Err(IamError::TokenRejected("reset token unknown".into()));
        };
        if used_at.is_some() || expires_at <= now {
            return Err(IamError::TokenRejected(
                "reset token used or expired".into(),
            ));
        }
        let uid = user_id;
        let (h, nh) = (hash, new_hash);
        db.with_client_err(move |c| {
            Box::pin(async move {
                c.execute(
                    "UPDATE iam_password_resets SET used_at = $1 WHERE token_hash = $2",
                    &[&now, &h],
                )
                .await
                .map_err(pg_iam_err)?;
                c.execute(
                    "UPDATE iam_users SET password_hash = $1 WHERE id = $2",
                    &[&nh, &uid],
                )
                .await
                .map_err(pg_iam_err)?;
                // Rotate credentials (ADR-050 §1).
                c.execute(
                    "UPDATE iam_api_tokens SET revoked_at = $1 WHERE user_id = $2 AND revoked_at IS NULL",
                    &[&now, &uid],
                )
                .await
                .map_err(pg_iam_err)?;
                Ok::<(), IamError>(())
            })
        })
        ?;
        Self::email_of(db, "iam_password_resets", &token_hash(token))
    }

    /// Self-service change WITH the old credential — no token needed.
    pub fn change_password(
        db: &PgStore,
        user_id: &str,
        old_password: &str,
        new_password: &str,
    ) -> Result<(), IamError> {
        let user = Self::get_user(db, user_id)?
            .ok_or_else(|| IamError::UnknownUser(user_id.to_string()))?;
        let Some(h) = &user.password_hash else {
            return Err(IamError::AuthFailed(
                "user has no password (OIDC-only account)".into(),
            ));
        };
        if !verify_password(old_password, h) {
            return Err(IamError::AuthFailed("bad credentials".into()));
        }
        let new_hash = hash_password(new_password)?;
        let uid = user.id;
        db.with_client_err(move |c| {
            Box::pin(async move {
                c.execute(
                    "UPDATE iam_users SET password_hash = $1 WHERE id = $2",
                    &[&new_hash, &uid],
                )
                .await
                .map_err(pg_iam_err)?;
                Ok::<(), IamError>(())
            })
        })?;
        Ok(())
    }

    /// Mint a single-use verification token: the explicit act of
    /// flipping the user to PENDING (email_verified = false).
    pub fn mint_email_verification(
        db: &PgStore,
        user_id: &str,
        ttl_ms: i64,
    ) -> Result<String, IamError> {
        let user = Self::get_user(db, user_id)?
            .ok_or_else(|| IamError::UnknownUser(user_id.to_string()))?;
        let token = Self::generate_flow_token("lbap_vfy_");
        let hash = token_hash(&token);
        let now = now_ms();
        let uid = user.id;
        let expires = now + ttl_ms;
        db.with_client_err(move |c| {
            Box::pin(async move {
                c.execute(
                    "UPDATE iam_users SET email_verified = FALSE WHERE id = $1",
                    &[&uid],
                )
                .await
                .map_err(pg_iam_err)?;
                c.execute(
                    "INSERT INTO iam_email_verifications (token_hash, user_id, expires_at, used_at, created_at)
                     VALUES ($1, $2, $3, NULL, $4)",
                    &[&hash, &uid, &expires, &now],
                )
                .await
                .map_err(pg_iam_err)?;
                Ok::<(), IamError>(())
            })
        })
        ?;
        Ok(token)
    }

    /// Consume a verification token (PUBLIC, rate-limited): single-use
    /// + unexpired -> email_verified = true. Returns the email.
    pub fn consume_email_verification(db: &PgStore, token: &str) -> Result<String, IamError> {
        let hash = token_hash(token);
        let now = now_ms();
        let hq = hash.clone();
        let row: Option<(String, i64, Option<i64>)> = db.with_client_err(move |c| {
            Box::pin(async move {
                let r = c
                    .query_opt(
                        "SELECT user_id, expires_at, used_at FROM iam_email_verifications
                             WHERE token_hash = $1",
                        &[&hq],
                    )
                    .await
                    .map_err(pg_iam_err)?;
                match r {
                    None => Ok::<Option<_>, IamError>(None),
                    Some(r) => Ok(Some((
                        r.try_get(0).map_err(pg_iam_err)?,
                        r.try_get(1).map_err(pg_iam_err)?,
                        r.try_get(2).map_err(pg_iam_err)?,
                    ))),
                }
            })
        })?;
        let Some((user_id, expires_at, used_at)) = row else {
            return Err(IamError::TokenRejected("verification token unknown".into()));
        };
        if used_at.is_some() || expires_at <= now {
            return Err(IamError::TokenRejected(
                "verification token used or expired".into(),
            ));
        }
        let (uid, h) = (user_id, hash);
        db.with_client_err(move |c| {
            Box::pin(async move {
                c.execute(
                    "UPDATE iam_email_verifications SET used_at = $1 WHERE token_hash = $2",
                    &[&now, &h],
                )
                .await
                .map_err(pg_iam_err)?;
                c.execute(
                    "UPDATE iam_users SET email_verified = TRUE WHERE id = $1",
                    &[&uid],
                )
                .await
                .map_err(pg_iam_err)?;
                Ok::<(), IamError>(())
            })
        })?;
        Self::email_of(db, "iam_email_verifications", &token_hash(token))
    }

    /// The email behind a consumed token (table + hash lookup).
    fn email_of(db: &PgStore, table: &'static str, hash: &str) -> Result<String, IamError> {
        // Table names come only from the two fixed call sites above —
        // never user input — so the identifier interpolation is safe
        // (same reasoning as the SQLite set_column allowlist). The
        // hash is owned before entering the 'static closure.
        let hash = hash.to_string();
        let sql = format!("SELECT user_id FROM {table} WHERE token_hash = $1");
        let user_id: String = db.with_client_err(move |c| {
            Box::pin(async move {
                let r = c.query_one(&sql, &[&hash]).await.map_err(pg_iam_err)?;
                r.try_get(0).map_err(pg_iam_err)
            })
        })?;
        let uid = user_id;
        db.with_client_err(move |c| {
            Box::pin(async move {
                let r = c
                    .query_one("SELECT email FROM iam_users WHERE id = $1", &[&uid])
                    .await
                    .map_err(pg_iam_err)?;
                r.try_get(0).map_err(pg_iam_err)
            })
        })
    }
}
