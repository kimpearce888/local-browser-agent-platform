//! `IamStore` — the multi-user identity plane (M4-03, ADR-043):
//! users, teams, role-based access control, scoped API tokens, a
//! hash-chained append-only audit log, the usage/budget ledger, and
//! versioned backup/restore with chain re-verification.
//!
//! Deliberate choices (see ADR-043 for the full reasoning):
//! - ALL timestamps are BIGINT epoch-milliseconds (numeric comparisons
//!   are unconditionally correct; the audit chain hashes canonical
//!   values).
//! - API tokens are 256-bit random (`lbap_` + 64 hex) stored as
//!   SHA-256 — a plain hash is cryptographically sufficient for
//!   256-bit tokens (no offline brute force) and keeps request auth
//!   fast; argon2 is reserved for LOW-entropy passwords.
//! - The audit chain is tamper-EVIDENT, not tamper-PROOF: a DB-write
//!   attacker can rewrite the whole chain consistently; the export
//!   function exists for off-box verification.
//! - RBAC is role→permission-set evaluated by `can()` — exhaustively
//!   tested, no ACL tables.

use crate::engine::{Db, StorageError};
use argon2::{Algorithm, Argon2, Params, Version};
use sha2::{Digest, Sha256};

pub const USER_ACTIVE: &str = "active";

/// ADR-050: login rate limit defaults — 10 attempts per address per
/// minute (every attempt counts; bounds Argon2id work per email).
pub const LOGIN_LIMIT: i64 = 10;
pub const LOGIN_WINDOW_MS: i64 = 60_000;
/// Global buckets for the public consumption routes.
pub const PASSWORD_RESET_LIMIT: i64 = 20;
pub const EMAIL_VERIFY_LIMIT: i64 = 20;
pub const PUBLIC_WINDOW_MS: i64 = 60_000;
pub const USER_DISABLED: &str = "disabled";

pub const ROLE_OWNER: &str = "owner";
pub const ROLE_ADMIN: &str = "admin";
pub const ROLE_MEMBER: &str = "member";
pub const ROLE_VIEWER: &str = "viewer";

/// Permissions evaluated by [`can`]. Exhaustive, small, and tested.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    View,
    Run,
    Edit,
    ManageMembers,
    ManageSecrets,
}

/// Role → permission set. `platform_admin` is evaluated separately
/// (implies everything platform-wide).
pub fn can(role: &str, permission: Permission) -> bool {
    let (view, run, edit, manage_members, manage_secrets): (bool, bool, bool, bool, bool) =
        match role {
            ROLE_OWNER | ROLE_ADMIN => (true, true, true, true, true),
            ROLE_MEMBER => (true, true, true, false, false),
            ROLE_VIEWER => (true, false, false, false, false),
            _ => (false, false, false, false, false),
        };
    match permission {
        Permission::View => view,
        Permission::Run => run,
        Permission::Edit => edit,
        Permission::ManageMembers => manage_members,
        Permission::ManageSecrets => manage_secrets,
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// 256-bit random token: `lbap_` + 64 lowercase hex chars.
pub fn generate_api_token() -> String {
    use std::fmt::Write as _;
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("system RNG");
    let mut s = String::with_capacity(5 + 64);
    s.push_str("lbap_");
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

pub fn token_hash(token: &str) -> String {
    sha256_hex(token.as_bytes())
}

/// Argon2id password hashing with a manual 16-byte salt, stored in a
/// self-describing format `lbap-argon2id$v1$<salt_hex>$<hash_hex>`
/// (password-hash 0.6 dropped PHC string helpers; secrets-vault already
/// uses the raw KDF path — this mirrors it, versioned for future
/// parameter upgrades).
const ARGON_M_KIB: u32 = 19_456; // 19 MiB, OWASP-recommended default
const ARGON_T: u32 = 2;
const ARGON_P: u32 = 1;

fn derive_password_bytes(password: &str, salt: &[u8]) -> Result<[u8; 32], IamError> {
    let mut out = [0u8; 32];
    let argon = Argon2::new(
        Algorithm::Argon2id,
        Version::V0x13,
        Params::new(ARGON_M_KIB, ARGON_T, ARGON_P, Some(32))
            .map_err(|e| IamError::Db(format!("argon2 params: {e}")))?,
    );
    argon
        .hash_password_into(password.as_bytes(), salt, &mut out)
        .map_err(|e| IamError::Db(format!("argon2 kdf: {e}")))?;
    Ok(out)
}

pub fn hash_password(password: &str) -> Result<String, IamError> {
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).map_err(|e| IamError::Db(format!("rng: {e}")))?;
    let hash = derive_password_bytes(password, &salt)?;
    Ok(format!(
        "lbap-argon2id$v1${}${}",
        hex::encode(salt),
        hex::encode(hash)
    ))
}

/// Constant-time equality over equal-length byte slices.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Verify a password against the stored format. Malformed stored
/// values verify as false (defensive, never panic).
pub fn verify_password(password: &str, stored: &str) -> bool {
    let parts: Vec<&str> = stored.split('$').collect();
    if parts.len() != 4 || parts[0] != "lbap-argon2id" || parts[1] != "v1" {
        return false;
    }
    let Ok(salt) = hex::decode(parts[2]) else {
        return false;
    };
    let Ok(expected) = hex::decode(parts[3]) else {
        return false;
    };
    match derive_password_bytes(password, &salt) {
        Ok(derived) => ct_eq(&derived, &expected),
        Err(_) => false,
    }
}

// ---------- rows ----------

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct UserRow {
    pub id: String,
    pub email: String,
    pub display_name: String,
    pub password_hash: Option<String>,
    pub platform_admin: bool,
    pub status: String,
    /// ADR-050: admin-created users (and every pre-existing row via
    /// the migration default) are VERIFIED — the admin vouches for the
    /// address; `mint_email_verification` is the explicit act of
    /// flipping a user to pending.
    pub email_verified: bool,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TeamRow {
    pub id: String,
    pub name: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MembershipRow {
    pub user_id: String,
    pub team_id: String,
    pub role: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ApiTokenRow {
    pub id: String,
    pub user_id: String,
    pub name: String,
    pub token_hash: String,
    pub scopes: Vec<String>,
    pub created_at: i64,
    pub expires_at: Option<i64>,
    pub revoked_at: Option<i64>,
    pub last_used_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AuditRow {
    pub seq: i64,
    pub ts_ms: i64,
    pub actor_user: Option<String>,
    pub actor_token: Option<String>,
    pub action: String,
    pub resource: String,
    pub detail_json: String,
    pub prev_hash: String,
    pub hash: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UsageRow {
    pub id: i64,
    pub ts_ms: i64,
    pub user_id: String,
    pub team_id: Option<String>,
    pub kind: String,
    pub amount: f64,
    pub note: String,
}

#[derive(Debug, thiserror::Error)]
pub enum IamError {
    #[error("email {0} already registered")]
    DuplicateEmail(String),
    #[error("unknown user {0}")]
    UnknownUser(String),
    #[error("unknown team {0}")]
    UnknownTeam(String),
    #[error("membership already exists")]
    DuplicateMembership,
    #[error("invalid scope expression {0:?}")]
    InvalidScope(String),
    #[error("authentication failed: {0}")]
    AuthFailed(String),
    #[error("token invalid, expired, revoked, or out of scope: {0}")]
    TokenRejected(String),
    #[error("audit chain broken at seq {0}: {1}")]
    ChainBroken(i64, String),
    #[error("budget exceeded for team {0}")]
    BudgetExceeded(String),
    #[error("rate limit exceeded for {0}")]
    RateLimited(String),
    #[error("database: {0}")]
    Db(String),
}

impl From<rusqlite::Error> for IamError {
    fn from(e: rusqlite::Error) -> Self {
        if e.to_string()
            .contains("UNIQUE constraint failed: iam_users.email")
        {
            return IamError::DuplicateEmail(String::new());
        }
        if e.to_string()
            .contains("UNIQUE constraint failed: iam_memberships.user_id")
        {
            return IamError::DuplicateMembership;
        }
        IamError::Db(e.to_string())
    }
}

impl From<IamError> for StorageError {
    fn from(e: IamError) -> Self {
        StorageError::Invariant(e.to_string())
    }
}

/// `Db::with_conn` yields `StorageError` from rusqlite failures; the
/// IAM surface keeps typed errors, so conversions run BOTH ways (the
/// DB shape flattens to `IamError::Db`).
impl From<StorageError> for IamError {
    fn from(e: StorageError) -> Self {
        // Db::with_conn flattens rusqlite errors to StorageError before
        // we ever see them — recover the typed UNIQUE violations here.
        let s = e.to_string();
        if s.contains("UNIQUE constraint failed: iam_users.email") {
            return IamError::DuplicateEmail(String::new());
        }
        if s.contains("UNIQUE constraint failed: iam_memberships.user_id") {
            return IamError::DuplicateMembership;
        }
        IamError::Db(s)
    }
}

// ---------- scope algebra ----------

/// `require_scope(granted, needed)` — dot-form with `*` wildcards per
/// segment (`runs:*` covers `runs:write`; `*` covers everything).
/// Invalid scope expressions (empty segments) are rejected at MINT
/// time via [`validate_scope`]; checking assumes valid inputs.
pub fn require_scope(granted: &str, needed: &str) -> bool {
    if granted == "*" {
        return true;
    }
    let g: Vec<&str> = granted.split(':').collect();
    let n: Vec<&str> = needed.split(':').collect();
    if g.len() > n.len() {
        return false;
    }
    g.iter()
        .zip(n.iter())
        .all(|(gv, nv)| *gv == "*" || gv.eq_ignore_ascii_case(nv))
}

/// Mint-time validation: non-empty segments only.
pub fn validate_scope(scope: &str) -> Result<(), IamError> {
    if scope.is_empty() || scope.split(':').any(|s| s.is_empty()) {
        return Err(IamError::InvalidScope(scope.to_string()));
    }
    Ok(())
}

pub fn token_scopes_allows(granted: &[String], needed: &str) -> bool {
    granted.iter().any(|g| require_scope(g, needed))
}

/// The canonical audit row fed into SHA-256. Field order IS the
/// format — changing it invalidates every stored chain, so it lives
/// here, once, with a version prefix for future migration safety.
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

pub const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// The complete IAM plane over a `Db` (SQLite here; the PostgreSQL
/// twin in storage-pg mirrors every function — parity suites prove
/// the equivalence).
pub struct IamStore;

impl IamStore {
    // ---------- users ----------

    pub fn create_user(
        db: &Db,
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
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO iam_users
                     (id, email, display_name, password_hash, platform_admin, status, email_verified, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7)",
                rusqlite::params![
                    id,
                    email,
                    display_name,
                    password_hash,
                    platform_admin as i64,
                    USER_ACTIVE,
                    now
                ],
            )?;
            Ok(())
        })
        .map_err(|e| {
            let e = IamError::from(e);
            match e {
                IamError::DuplicateEmail(_) => IamError::DuplicateEmail(email.to_string()),
                other => other,
            }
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

    pub fn get_user_by_email(db: &Db, email: &str) -> Result<Option<UserRow>, IamError> {
        db.with_conn(|conn| {
            user_from_query(conn.query_row(
                "SELECT id, email, display_name, password_hash, platform_admin, status, email_verified, created_at
                 FROM iam_users WHERE email = ?1",
                [email],
                iam_user_mapper,
            ))
        })
        .map_err(IamError::from)
    }

    pub fn get_user(db: &Db, id: &str) -> Result<Option<UserRow>, IamError> {
        db.with_conn(|conn| {
            user_from_query(conn.query_row(
                "SELECT id, email, display_name, password_hash, platform_admin, status, email_verified, created_at
                 FROM iam_users WHERE id = ?1",
                [id],
                iam_user_mapper,
            ))
        })
        .map_err(IamError::from)
    }

    /// Password login: active user + argon2 verify. Both failure
    /// shapes collapse to the same generic error (no user
    /// enumeration oracle).
    pub fn login_password(db: &Db, email: &str, password: &str) -> Result<UserRow, IamError> {
        // ADR-050: every attempt (success or failure) counts against a
        // fixed window per address — the point is bounding Argon2id
        // work per email, not merely punishing failures.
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

    pub fn set_user_status(db: &Db, user_id: &str, status: &str) -> Result<(), IamError> {
        let n = db
            .with_conn(|conn| {
                Ok(conn.execute(
                    "UPDATE iam_users SET status = ?1 WHERE id = ?2",
                    [status, user_id],
                )?)
            })
            .map_err(IamError::from)?;
        if n == 0 {
            return Err(IamError::UnknownUser(user_id.into()));
        }
        Ok(())
    }

    // ---------- teams & memberships ----------

    pub fn create_team(db: &Db, name: &str) -> Result<TeamRow, IamError> {
        let id = format!("team-{}", uuid_like());
        let now = now_ms();
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO iam_teams (id, name, created_at) VALUES (?1, ?2, ?3)",
                rusqlite::params![id, name, now],
            )?;
            Ok(())
        })
        .map_err(IamError::from)?;
        Ok(TeamRow {
            id,
            name: name.to_string(),
            created_at: now,
        })
    }

    pub fn add_member(
        db: &Db,
        team_id: &str,
        user_id: &str,
        role: &str,
    ) -> Result<MembershipRow, IamError> {
        if !matches!(role, ROLE_OWNER | ROLE_ADMIN | ROLE_MEMBER | ROLE_VIEWER) {
            return Err(IamError::InvalidScope(role.to_string()));
        }
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO iam_memberships (user_id, team_id, role) VALUES (?1, ?2, ?3)",
                rusqlite::params![user_id, team_id, role],
            )?;
            Ok(())
        })
        .map_err(IamError::from)?;
        Ok(MembershipRow {
            user_id: user_id.into(),
            team_id: team_id.into(),
            role: role.into(),
        })
    }

    pub fn memberships_of(db: &Db, user_id: &str) -> Result<Vec<MembershipRow>, IamError> {
        db.with_conn(|conn| {
            let mut stmt = conn
                .prepare("SELECT user_id, team_id, role FROM iam_memberships WHERE user_id = ?1")?;
            let rows = stmt
                .query_map([user_id], |r| {
                    Ok(MembershipRow {
                        user_id: r.get(0)?,
                        team_id: r.get(1)?,
                        role: r.get(2)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .map_err(IamError::from)
    }

    pub fn set_member_role(
        db: &Db,
        team_id: &str,
        user_id: &str,
        role: &str,
    ) -> Result<(), IamError> {
        if !matches!(role, ROLE_OWNER | ROLE_ADMIN | ROLE_MEMBER | ROLE_VIEWER) {
            return Err(IamError::InvalidScope(role.to_string()));
        }
        let n = db
            .with_conn(|conn| {
                Ok(conn.execute(
                    "UPDATE iam_memberships SET role = ?1 WHERE team_id = ?2 AND user_id = ?3",
                    rusqlite::params![role, team_id, user_id],
                )?)
            })
            .map_err(IamError::from)?;
        if n == 0 {
            return Err(IamError::UnknownTeam(team_id.into()));
        }
        Ok(())
    }

    /// The ONE authorization question: may this user (optionally
    /// platform-wide) exercise `permission`? Team-scoped when a team
    /// is given; platform_admin overrides everything.
    pub fn authorize(
        db: &Db,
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
            Some(team) => {
                let role = Self::role_of(db, user_id, team)?;
                Ok(role.map(|r| can(&r, permission)).unwrap_or(false))
            }
        }
    }

    pub fn role_of(db: &Db, user_id: &str, team_id: &str) -> Result<Option<String>, IamError> {
        db.with_conn(|conn| {
            match conn.query_row(
                "SELECT role FROM iam_memberships WHERE user_id = ?1 AND team_id = ?2",
                [user_id, team_id],
                |r| r.get::<_, String>(0),
            ) {
                Ok(role) => Ok(Some(role)),
                Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                Err(e) => Err(e.into()),
            }
        })
        .map_err(IamError::from)
    }

    // ---------- scoped API tokens ----------

    /// Mint a token; returns (row, PLAINTEXT) — the plaintext is shown
    /// ONCE at mint time and never stored.
    pub fn create_api_token(
        db: &Db,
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
            serde_json::to_string(scopes).map_err(|e| IamError::Db(format!("scopes json: {e}")))?;
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO iam_api_tokens
                     (id, user_id, name, token_hash, scopes_json, created_at, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![id, user_id, name, hash, scopes_json, now, expires_at],
            )?;
            Ok(())
        })
        .map_err(IamError::from)?;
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

    /// THE request-time check: token valid (unrevoked, unexpired,
    /// owner active) AND covers `needed`. Stamps last_used_at and
    /// audits the attempt on success.
    pub fn authorize_api_token(
        db: &Db,
        plaintext: &str,
        needed_scope: &str,
    ) -> Result<ApiTokenRow, IamError> {
        let hash = token_hash(plaintext);
        let row = db
            .with_conn(|conn| {
                match conn.query_row(
                    "SELECT id, user_id, name, token_hash, scopes_json, created_at,
                            expires_at, revoked_at, last_used_at
                     FROM iam_api_tokens WHERE token_hash = ?1",
                    [&hash],
                    |r| {
                        let scopes_json: String = r.get(4)?;
                        Ok(ApiTokenRow {
                            id: r.get(0)?,
                            user_id: r.get(1)?,
                            name: r.get(2)?,
                            token_hash: r.get(3)?,
                            scopes: serde_json::from_str(&scopes_json).map_err(|e| {
                                rusqlite::Error::ToSqlConversionFailure(Box::new(IamError::Db(
                                    format!("scopes: {e}"),
                                )))
                            })?,
                            created_at: r.get(5)?,
                            expires_at: r.get(6)?,
                            revoked_at: r.get(7)?,
                            last_used_at: r.get(8)?,
                        })
                    },
                ) {
                    Ok(row) => Ok(Some(row)),
                    Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                    Err(e) => Err(e.into()),
                }
            })
            .map_err(IamError::from)?;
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
        db.with_conn(|conn| {
            Ok(conn.execute(
                "UPDATE iam_api_tokens SET last_used_at = ?1 WHERE id = ?2",
                rusqlite::params![now, row.id],
            )?)
        })
        .map_err(IamError::from)?;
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

    pub fn revoke_api_token(db: &Db, token_id: &str) -> Result<(), IamError> {
        let now = now_ms();
        let n = db
            .with_conn(|conn| {
                Ok(conn.execute(
                    "UPDATE iam_api_tokens SET revoked_at = ?1 WHERE id = ?2 AND revoked_at IS NULL",
                    rusqlite::params![now, token_id],
                )?)
            })
            .map_err(IamError::from)?;
        if n == 0 {
            return Err(IamError::TokenRejected(format!(
                "token {token_id} already revoked or unknown"
            )));
        }
        Ok(())
    }

    // ---------- audit chain (append-only, hash-chained) ----------

    /// Append one audit row; the chain links prev_hash -> hash. Runs
    /// INSIDE one connection so concurrent writers serialize on the
    /// database lock (sqlite) / the client mutex (pg).
    /// 192-bit random reset/verification token: `lbap_rst_` or
    /// `lbap_vfy_` + 48 lowercase hex. Only the SHA-256 hash is stored
    /// (same discipline as API tokens).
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

    /// Fixed-window rate limiter (ADR-050 §3): the call itself is the
    /// increment; when the current window's count would exceed
    /// `limit`, reject with `RateLimited`. Windows expire lazily on
    /// next touch — no background sweeps. The burst-boundary weakness
    /// (2x limit across a window edge) is recorded and accepted.
    pub fn rate_limit(db: &Db, bucket: &str, limit: i64, window_ms: i64) -> Result<(), IamError> {
        if limit <= 0 || window_ms <= 0 {
            return Err(IamError::Db("limit and window must be positive".into()));
        }
        let now = now_ms();
        let bucket = bucket.to_string();
        // Query (pure SQL), decide (domain), write (pure SQL) — the
        // established authorize() pattern; the store's single Mutex
        // serializes interleaved callers.
        let row: Option<(i64, i64)> = db
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT window_start, count FROM iam_rate_limits WHERE bucket = ?1",
                    [&bucket],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .map(Some)
                .or_else(|e| match e {
                    rusqlite::Error::QueryReturnedNoRows => Ok(None),
                    e => Err(e.into()),
                })
            })
            .map_err(IamError::from)?;
        match row {
            Some((start, count)) if start + window_ms > now => {
                if count + 1 > limit {
                    return Err(IamError::RateLimited(bucket));
                }
                db.with_conn(|conn| {
                    Ok(conn.execute(
                        "UPDATE iam_rate_limits SET count = count + 1 WHERE bucket = ?1",
                        [&bucket],
                    )?)
                })
                .map_err(IamError::from)?;
            }
            Some(_) => {
                // Stale window: start a fresh one at this count.
                db.with_conn(|conn| {
                    Ok(conn.execute(
                        "UPDATE iam_rate_limits SET window_start = ?1, count = 1 WHERE bucket = ?2",
                        rusqlite::params![now, bucket],
                    )?)
                })
                .map_err(IamError::from)?;
            }
            None => {
                db.with_conn(|conn| {
                    Ok(conn.execute(
                        "INSERT INTO iam_rate_limits (bucket, window_start, count) VALUES (?1, ?2, 1)",
                        rusqlite::params![bucket, now],
                    )?)
                })
                .map_err(IamError::from)?;
            }
        }
        Ok(())
    }

    /// Mint a single-use password-reset token for `user_id` (ADR-050
    /// §1): the raw token is returned ONCE and delivered out-of-band
    /// (the enrollment-token contract — no email infrastructure).
    pub fn mint_password_reset(db: &Db, user_id: &str, ttl_ms: i64) -> Result<String, IamError> {
        let user = Self::get_user(db, user_id)?
            .ok_or_else(|| IamError::UnknownUser(user_id.to_string()))?;
        let token = Self::generate_flow_token("lbap_rst_");
        let hash = token_hash(&token);
        let now = now_ms();
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO iam_password_resets (token_hash, user_id, expires_at, used_at, created_at)
                 VALUES (?1, ?2, ?3, NULL, ?4)",
                rusqlite::params![hash, user.id, now + ttl_ms, now],
            )?;
            Ok(())
        })
        .map_err(IamError::from)?;
        Ok(token)
    }

    /// Consume a password-reset token (PUBLIC path — the caller is
    /// locked out by definition): single-use + unexpired → rewrite the
    /// Argon2id hash and REVOKE every API token the user owns
    /// (credential rotation). Unknown/expired/used all answer the same
    /// generic rejection — no token-validity oracle. Returns the email.
    pub fn consume_password_reset(
        db: &Db,
        token: &str,
        new_password: &str,
    ) -> Result<String, IamError> {
        let hash = token_hash(token);
        let now = now_ms();
        let new_hash = hash_password(new_password)?;
        // Lookup (pure SQL), validate (domain), apply (pure SQL).
        let row: Option<(String, i64, Option<i64>)> = db
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT user_id, expires_at, used_at FROM iam_password_resets
                     WHERE token_hash = ?1",
                    [&hash],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .map(Some)
                .or_else(|e| match e {
                    rusqlite::Error::QueryReturnedNoRows => Ok(None),
                    e => Err(e.into()),
                })
            })
            .map_err(IamError::from)?;
        let Some((user_id, expires_at, used_at)) = row else {
            return Err(IamError::TokenRejected("reset token unknown".into()));
        };
        if used_at.is_some() || expires_at <= now {
            return Err(IamError::TokenRejected(
                "reset token used or expired".into(),
            ));
        }
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE iam_password_resets SET used_at = ?1 WHERE token_hash = ?2",
                rusqlite::params![now, hash],
            )?;
            conn.execute(
                "UPDATE iam_users SET password_hash = ?1 WHERE id = ?2",
                rusqlite::params![new_hash, user_id],
            )?;
            // Rotate credentials: a reset that leaves old tokens valid
            // is half a reset (ADR-050 §1).
            conn.execute(
                "UPDATE iam_api_tokens SET revoked_at = ?1 WHERE user_id = ?2 AND revoked_at IS NULL",
                rusqlite::params![now, user_id],
            )?;
            Ok(())
        })
        .map_err(IamError::from)?;
        Self::email_of_reset(db, &hash)
    }

    fn email_of_reset(db: &Db, hash: &str) -> Result<String, IamError> {
        db.with_conn(|conn| {
            let user_id: String = conn.query_row(
                "SELECT user_id FROM iam_password_resets WHERE token_hash = ?1",
                [hash],
                |r| r.get(0),
            )?;
            let email: String = conn.query_row(
                "SELECT email FROM iam_users WHERE id = ?1",
                [&user_id],
                |r| r.get(0),
            )?;
            Ok(email)
        })
        .map_err(IamError::from)
    }

    /// Self-service password change WITH the old credential in hand —
    /// no token delivery needed. Old password must verify.
    pub fn change_password(
        db: &Db,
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
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE iam_users SET password_hash = ?1 WHERE id = ?2",
                rusqlite::params![new_hash, user_id],
            )?;
            Ok(())
        })
        .map_err(IamError::from)?;
        Ok(())
    }

    /// Mint a single-use email-verification token: the explicit act of
    /// flipping the user to PENDING (email_verified = 0). Returns the
    /// raw token once (out-of-band delivery).
    pub fn mint_email_verification(
        db: &Db,
        user_id: &str,
        ttl_ms: i64,
    ) -> Result<String, IamError> {
        let user = Self::get_user(db, user_id)?
            .ok_or_else(|| IamError::UnknownUser(user_id.to_string()))?;
        let token = Self::generate_flow_token("lbap_vfy_");
        let hash = token_hash(&token);
        let now = now_ms();
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE iam_users SET email_verified = 0 WHERE id = ?1",
                [&user.id],
            )?;
            conn.execute(
                "INSERT INTO iam_email_verifications (token_hash, user_id, expires_at, used_at, created_at)
                 VALUES (?1, ?2, ?3, NULL, ?4)",
                rusqlite::params![hash, user.id, now + ttl_ms, now],
            )?;
            Ok(())
        })
        .map_err(IamError::from)?;
        Ok(token)
    }

    /// Consume an email-verification token (PUBLIC, rate-limited):
    /// single-use + unexpired → email_verified = 1. Returns the email.
    pub fn consume_email_verification(db: &Db, token: &str) -> Result<String, IamError> {
        let hash = token_hash(token);
        let now = now_ms();
        // Lookup (pure SQL), validate (domain), apply (pure SQL).
        let row: Option<(String, i64, Option<i64>)> = db
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT user_id, expires_at, used_at FROM iam_email_verifications
                     WHERE token_hash = ?1",
                    [&hash],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .map(Some)
                .or_else(|e| match e {
                    rusqlite::Error::QueryReturnedNoRows => Ok(None),
                    e => Err(e.into()),
                })
            })
            .map_err(IamError::from)?;
        let Some((user_id, expires_at, used_at)) = row else {
            return Err(IamError::TokenRejected("verification token unknown".into()));
        };
        if used_at.is_some() || expires_at <= now {
            return Err(IamError::TokenRejected(
                "verification token used or expired".into(),
            ));
        }
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE iam_email_verifications SET used_at = ?1 WHERE token_hash = ?2",
                rusqlite::params![now, hash],
            )?;
            conn.execute(
                "UPDATE iam_users SET email_verified = 1 WHERE id = ?1",
                [&user_id],
            )?;
            Ok(())
        })
        .map_err(IamError::from)?;
        // Look up the email for the response body.
        Self::email_of_verification(db, &hash)
    }

    fn email_of_verification(db: &Db, hash: &str) -> Result<String, IamError> {
        db.with_conn(|conn| {
            let user_id: String = conn.query_row(
                "SELECT user_id FROM iam_email_verifications WHERE token_hash = ?1",
                [hash],
                |r| r.get(0),
            )?;
            let email: String = conn.query_row(
                "SELECT email FROM iam_users WHERE id = ?1",
                [&user_id],
                |r| r.get(0),
            )?;
            Ok(email)
        })
        .map_err(IamError::from)
    }

    pub fn audit(
        db: &Db,
        actor_user: Option<&str>,
        actor_token: Option<&str>,
        action: &str,
        resource: &str,
        detail_json: &str,
    ) -> Result<AuditRow, IamError> {
        db.with_conn(|conn| {
            let prev_hash: String = match conn.query_row(
                "SELECT hash FROM iam_audit_log ORDER BY seq DESC LIMIT 1",
                [],
                |r| r.get::<_, String>(0),
            ) {
                Ok(h) => h,
                Err(rusqlite::Error::QueryReturnedNoRows) => GENESIS_HASH.to_string(),
                Err(e) => return Err(e.into()),
            };
            let ts = now_ms();
            let candidate = AuditRow {
                seq: 0, // assigned by the INSERT; not part of the hash
                ts_ms: ts,
                actor_user: actor_user.map(String::from),
                actor_token: actor_token.map(String::from),
                action: action.into(),
                resource: resource.into(),
                detail_json: detail_json.into(),
                prev_hash: prev_hash.clone(),
                hash: String::new(),
            };
            let hash = audit_hash(&candidate);
            conn.execute(
                "INSERT INTO iam_audit_log
                     (ts_ms, actor_user, actor_token, action, resource, detail_json, prev_hash, hash)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                rusqlite::params![
                    ts, actor_user, actor_token, action, resource, detail_json, prev_hash, hash
                ],
            )?;
            let seq = conn.last_insert_rowid();
            Ok(AuditRow { seq, hash, ..candidate })
        })
        .map_err(IamError::from)
    }

    /// Recompute the chain over all rows. Returns the last row, or
    /// ChainBroken(i, why) naming the FIRST break — the tamper-evidence
    /// proof point.
    pub fn verify_audit_chain(db: &Db) -> Result<AuditRow, IamError> {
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

    /// Append-only export: every row, in seq order. The caller can
    /// persist this off-box and verify later with the same algorithm.
    pub fn export_audit(db: &Db) -> Result<Vec<AuditRow>, IamError> {
        db.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT seq, ts_ms, actor_user, actor_token, action, resource,
                        detail_json, prev_hash, hash
                 FROM iam_audit_log ORDER BY seq ASC",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(AuditRow {
                        seq: r.get(0)?,
                        ts_ms: r.get(1)?,
                        actor_user: r.get(2)?,
                        actor_token: r.get(3)?,
                        action: r.get(4)?,
                        resource: r.get(5)?,
                        detail_json: r.get(6)?,
                        prev_hash: r.get(7)?,
                        hash: r.get(8)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .map_err(IamError::from)
    }

    // ---------- usage ledger & budgets ----------

    pub fn record_usage(
        db: &Db,
        user_id: &str,
        team_id: Option<&str>,
        kind: &str,
        amount: f64,
        note: &str,
    ) -> Result<(), IamError> {
        if !matches!(kind, "runs" | "agent_tokens" | "browser_minutes") {
            return Err(IamError::InvalidScope(kind.to_string()));
        }
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO iam_usage_ledger (ts_ms, user_id, team_id, kind, amount, note)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![now_ms(), user_id, team_id, kind, amount, note],
            )?;
            Ok(())
        })
        .map_err(IamError::from)
    }

    pub fn set_budget(db: &Db, team_id: &str, monthly_limit: f64) -> Result<(), IamError> {
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO iam_budgets (team_id, monthly_limit) VALUES (?1, ?2)
                 ON CONFLICT(team_id) DO UPDATE SET monthly_limit = ?2",
                rusqlite::params![team_id, monthly_limit],
            )?;
            Ok(())
        })
        .map_err(IamError::from)
    }

    /// Spend for a team in the CURRENT calendar month (UTC); an
    /// unset budget means unlimited (returns Ok).
    pub fn check_budget(db: &Db, team_id: &str, projected: f64) -> Result<(), IamError> {
        let limit = db
            .with_conn(|conn| {
                match conn.query_row(
                    "SELECT monthly_limit FROM iam_budgets WHERE team_id = ?1",
                    [team_id],
                    |r| r.get::<_, f64>(0),
                ) {
                    Ok(l) => Ok(Some(l)),
                    Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                    Err(e) => Err(e.into()),
                }
            })
            .map_err(IamError::from)?;
        let Some(limit) = limit else {
            return Ok(());
        };
        let month_start = month_start_ms(now_ms());
        let spend: f64 = db
            .with_conn(|conn| {
                Ok(conn.query_row(
                    "SELECT COALESCE(SUM(amount), 0.0) FROM iam_usage_ledger
                     WHERE team_id = ?1 AND ts_ms >= ?2",
                    rusqlite::params![team_id, month_start],
                    |r| r.get(0),
                )?)
            })
            .map_err(IamError::from)?;
        if spend + projected > limit {
            return Err(IamError::BudgetExceeded(team_id.into()));
        }
        Ok(())
    }

    // ---------- backup / restore (ADR-043 §5) ----------

    /// Versioned full snapshot of the IAM plane.
    pub fn backup(db: &Db) -> Result<IamSnapshot, IamError> {
        let users = db
            .with_conn(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, email, display_name, password_hash, platform_admin, status, email_verified, created_at
                     FROM iam_users ORDER BY created_at",
                )?;
                let rows = stmt
                    .query_map([], iam_user_mapper)?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .map_err(IamError::from)?;
        let teams = db
            .with_conn(|conn| {
                let mut stmt =
                    conn.prepare("SELECT id, name, created_at FROM iam_teams ORDER BY created_at")?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok(TeamRow {
                            id: r.get(0)?,
                            name: r.get(1)?,
                            created_at: r.get(2)?,
                        })
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .map_err(IamError::from)?;
        let memberships = db
            .with_conn(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT user_id, team_id, role FROM iam_memberships ORDER BY team_id, user_id",
                )?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok(MembershipRow {
                            user_id: r.get(0)?,
                            team_id: r.get(1)?,
                            role: r.get(2)?,
                        })
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .map_err(IamError::from)?;
        let tokens = db
            .with_conn(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, user_id, name, token_hash, scopes_json, created_at,
                            expires_at, revoked_at, last_used_at
                     FROM iam_api_tokens ORDER BY created_at",
                )?;
                let rows = stmt
                    .query_map([], |r| {
                        let scopes_json: String = r.get(4)?;
                        Ok(ApiTokenRow {
                            id: r.get(0)?,
                            user_id: r.get(1)?,
                            name: r.get(2)?,
                            token_hash: r.get(3)?,
                            scopes: serde_json::from_str(&scopes_json).map_err(|e| {
                                rusqlite::Error::ToSqlConversionFailure(Box::new(IamError::Db(
                                    format!("scopes: {e}"),
                                )))
                            })?,
                            created_at: r.get(5)?,
                            expires_at: r.get(6)?,
                            revoked_at: r.get(7)?,
                            last_used_at: r.get(8)?,
                        })
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .map_err(IamError::from)?;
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

    /// Restore into a (typically FRESH) store, then RE-VERIFY the audit
    /// chain — a restored tampered chain is reported, never silently
    /// trusted. Returns per-table counts.
    pub fn restore(db: &Db, snapshot: &IamSnapshot) -> Result<RestoreReport, IamError> {
        db.with_conn(|conn| {
            conn.execute_batch("DELETE FROM iam_usage_ledger;
                                DELETE FROM iam_budgets;
                                DELETE FROM iam_audit_log;
                                DELETE FROM iam_api_tokens;
                                DELETE FROM iam_memberships;
                                DELETE FROM iam_teams;
                                DELETE FROM iam_users;")?;
            for u in &snapshot.users {
                conn.execute(
                    "INSERT INTO iam_users
                         (id, email, display_name, password_hash, platform_admin, status, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    rusqlite::params![
                        u.id, u.email, u.display_name, u.password_hash,
                        u.platform_admin as i64, u.status, u.created_at
                    ],
                )?;
            }
            for t in &snapshot.teams {
                conn.execute(
                    "INSERT INTO iam_teams (id, name, created_at) VALUES (?1, ?2, ?3)",
                    rusqlite::params![t.id, t.name, t.created_at],
                )?;
            }
            for m in &snapshot.memberships {
                conn.execute(
                    "INSERT INTO iam_memberships (user_id, team_id, role) VALUES (?1, ?2, ?3)",
                    rusqlite::params![m.user_id, m.team_id, m.role],
                )?;
            }
            for t in &snapshot.tokens {
                let scopes_json = serde_json::to_string(&t.scopes)
                    .map_err(|e| IamError::Db(format!("scopes: {e}")))?;
                conn.execute(
                    "INSERT INTO iam_api_tokens
                         (id, user_id, name, token_hash, scopes_json, created_at,
                          expires_at, revoked_at, last_used_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    rusqlite::params![
                        t.id, t.user_id, t.name, t.token_hash, scopes_json, t.created_at,
                        t.expires_at, t.revoked_at, t.last_used_at
                    ],
                )?;
            }
            for a in &snapshot.audit {
                conn.execute(
                    "INSERT INTO iam_audit_log
                         (seq, ts_ms, actor_user, actor_token, action, resource,
                          detail_json, prev_hash, hash)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    rusqlite::params![
                        a.seq, a.ts_ms, a.actor_user, a.actor_token, a.action,
                        a.resource, a.detail_json, a.prev_hash, a.hash
                    ],
                )?;
            }
            Ok(())
        })
        .map_err(IamError::from)?;
        // Verification AFTER the write — the honest restore gate.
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
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct IamSnapshot {
    pub version: u32,
    pub users: Vec<UserRow>,
    pub teams: Vec<TeamRow>,
    pub memberships: Vec<MembershipRow>,
    pub tokens: Vec<ApiTokenRow>,
    pub audit: Vec<AuditRow>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RestoreReport {
    pub users: usize,
    pub teams: usize,
    pub memberships: usize,
    pub tokens: usize,
    pub audit_rows: usize,
    pub audit_chain_head: String,
}

/// UTC month start for budget windows. Civil-date math via chrono
/// (honest across month lengths); falls back to the epoch on a
/// wildly-out-of-range clock.
fn month_start_ms(now: i64) -> i64 {
    use chrono::Datelike;
    let secs = now / 1000;
    let dt = chrono::DateTime::from_timestamp(secs, 0).unwrap_or(chrono::DateTime::UNIX_EPOCH);
    chrono::NaiveDate::from_ymd_opt(dt.year(), dt.month(), 1)
        .and_then(|first| first.and_hms_opt(0, 0, 0))
        .map(|m| m.and_utc().timestamp_millis())
        .unwrap_or(0)
}

fn user_from_query(row: Result<UserRow, rusqlite::Error>) -> Result<Option<UserRow>, StorageError> {
    match row {
        Ok(u) => Ok(Some(u)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn iam_user_mapper(r: &rusqlite::Row<'_>) -> rusqlite::Result<UserRow> {
    Ok(UserRow {
        id: r.get(0)?,
        email: r.get(1)?,
        display_name: r.get(2)?,
        password_hash: r.get(3)?,
        platform_admin: r.get::<_, i64>(4)? != 0,
        status: r.get(5)?,
        email_verified: r.get::<_, i64>(6)? != 0,
        created_at: r.get(7)?,
    })
}

/// 96-bit random hex id (same discipline as storage-pg::cluster).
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
