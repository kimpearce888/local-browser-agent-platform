//! M4-03a PostgreSQL parity suite (ADR-043): THE SAME properties as
//! crates/storage/tests/iam_sqlite.rs, asserted against REAL
//! PostgreSQL via `storage_pg::iam::IamStore` — backend divergence
//! cannot hide because the two suites are written in lockstep.

use std::sync::{Mutex, MutexGuard, OnceLock};
use storage::iam::{can, generate_api_token, token_hash, Permission};
use storage::iam::{IamError, IamSnapshot, ROLE_MEMBER, ROLE_OWNER, ROLE_VIEWER};
use storage_pg::iam::IamStore;
use storage_pg::PgStore;

fn pg_url() -> Option<String> {
    std::env::var("LBAP_TEST_PG_URL")
        .ok()
        .filter(|s| !s.is_empty())
}

fn test_lock() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let mutex = LOCK.get_or_init(|| Mutex::new(()));
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn open_pg() -> (MutexGuard<'static, ()>, PgStore) {
    let guard = test_lock();
    let url = pg_url().expect("caller checks LBAP_TEST_PG_URL");
    let pg = PgStore::connect(&url).expect("pg connect");
    pg.migrate().expect("migrate");
    pg.with_client(|c| {
        Box::pin(async move {
            c.batch_execute(
                "TRUNCATE iam_rate_limits, iam_password_resets, iam_email_verifications,
                         iam_audit_log, iam_usage_ledger, iam_budgets, iam_api_tokens,
                         iam_memberships, iam_teams, iam_users;
                 ALTER SEQUENCE iam_audit_log_seq_seq RESTART WITH 1;",
            )
            .await
            .map_err(storage_pg::pg_err)?;
            Ok(())
        })
    })
    .expect("truncate iam tables");
    (guard, pg)
}

#[test]
fn users_teams_rbac_matrix_on_real_pg() {
    let Some(_) = pg_url() else {
        eprintln!("SKIPPED (no LBAP_TEST_PG_URL)");
        return;
    };
    let _guard = open_pg();
    let pg = PgStore::connect(&pg_url().unwrap()).expect("connect");

    // RBAC matrix identical to SQLite (pure function).
    assert!(can(ROLE_OWNER, Permission::ManageSecrets));
    assert!(!can(ROLE_MEMBER, Permission::ManageMembers));
    assert!(!can(ROLE_VIEWER, Permission::Run));
    assert!(!can("ghost", Permission::View));

    let owner = IamStore::create_user(&pg, "owner@pg", "O", Some("pw"), false).expect("owner");
    let member = IamStore::create_user(&pg, "member@pg", "M", None, false).expect("member");
    let viewer = IamStore::create_user(&pg, "viewer@pg", "V", None, false).expect("viewer");
    let plat = IamStore::create_user(&pg, "plat@pg", "P", None, true).expect("plat");

    let dup = IamStore::create_user(&pg, "owner@pg", "D", None, false).expect_err("unique email");
    assert!(matches!(dup, IamError::DuplicateEmail(_)), "{dup}");

    let team = IamStore::create_team(&pg, "pg-core").expect("team");
    IamStore::add_member(&pg, &team.id, &owner.id, ROLE_OWNER).expect("owner in");
    IamStore::add_member(&pg, &team.id, &member.id, ROLE_MEMBER).expect("member in");
    let dup_member =
        IamStore::add_member(&pg, &team.id, &member.id, ROLE_MEMBER).expect_err("PK(user,team)");
    assert!(matches!(dup_member, IamError::DuplicateMembership));
    IamStore::add_member(&pg, &team.id, &viewer.id, ROLE_VIEWER).expect("viewer in");

    assert!(IamStore::authorize(&pg, &member.id, Some(&team.id), Permission::Edit).unwrap());
    assert!(
        !IamStore::authorize(&pg, &member.id, Some(&team.id), Permission::ManageMembers).unwrap()
    );
    assert!(IamStore::authorize(&pg, &viewer.id, Some(&team.id), Permission::View).unwrap());
    assert!(!IamStore::authorize(&pg, &viewer.id, Some(&team.id), Permission::Run).unwrap());
    assert!(IamStore::authorize(&pg, &plat.id, None, Permission::ManageSecrets).unwrap());
    assert!(!IamStore::authorize(&pg, &viewer.id, None, Permission::View).unwrap());

    // Promotion flips the answer; role identity persists.
    IamStore::set_member_role(&pg, &team.id, &viewer.id, ROLE_MEMBER).expect("promote");
    assert!(IamStore::authorize(&pg, &viewer.id, Some(&team.id), Permission::Run).unwrap());
    assert_eq!(
        IamStore::role_of(&pg, &viewer.id, &team.id)
            .expect("role")
            .as_deref(),
        Some(ROLE_MEMBER)
    );

    // Password login on REAL PG (argon2id in the DB, generic failures).
    assert!(IamStore::login_password(&pg, "owner@pg", "pw").is_ok());
    assert!(matches!(
        IamStore::login_password(&pg, "owner@pg", "nope").expect_err("bad pw"),
        IamError::AuthFailed(_)
    ));
}

#[test]
fn api_token_lifecycle_on_real_pg() {
    let Some(_) = pg_url() else {
        eprintln!("SKIPPED (no LBAP_TEST_PG_URL)");
        return;
    };
    let _guard = open_pg();
    let pg = PgStore::connect(&pg_url().unwrap()).expect("connect");
    let u = IamStore::create_user(&pg, "ci@pg", "CI", None, false).expect("user");
    let (tok, plaintext) = IamStore::create_api_token(
        &pg,
        &u.id,
        "runner",
        &["runs:read".to_string(), "sessions:*".to_string()],
        Some(120_000),
    )
    .expect("mint");
    assert!(plaintext.starts_with("lbap_"));
    assert_eq!(token_hash(&plaintext), tok.token_hash);

    let auth = IamStore::authorize_api_token(&pg, &plaintext, "runs:read").expect("authorize");
    assert_eq!(auth.id, tok.id);
    let scoped = IamStore::authorize_api_token(&pg, &plaintext, "sessions:write")
        .expect("sessions:* covers sessions:write");
    let _ = scoped;
    let denied =
        IamStore::authorize_api_token(&pg, &plaintext, "secrets:read").expect_err("out of scope");
    assert!(matches!(denied, IamError::TokenRejected(_)));

    // last_used stamped on successful authorize.
    let reread = IamStore::backup(&pg).expect("backup");
    let used = reread
        .tokens
        .iter()
        .find(|t| t.id == tok.id)
        .expect("token row");
    assert!(used.last_used_at.is_some(), "last_used_at stamped");

    IamStore::revoke_api_token(&pg, &tok.id).expect("revoke");
    assert!(matches!(
        IamStore::authorize_api_token(&pg, &plaintext, "runs:read").expect_err("revoked"),
        IamError::TokenRejected(_)
    ));

    // 256-bit randomness and stable hashing (same shape as SQLite).
    let a = generate_api_token();
    let b = generate_api_token();
    assert_ne!(a, b);
    assert_eq!(token_hash(&a).len(), 64);
}

#[test]
fn audit_chain_tamper_evidence_on_real_pg() {
    let Some(_) = pg_url() else {
        eprintln!("SKIPPED (no LBAP_TEST_PG_URL)");
        return;
    };
    let _guard = open_pg();
    let pg = PgStore::connect(&pg_url().unwrap()).expect("connect");
    for i in 0..4 {
        IamStore::audit(
            &pg,
            Some("actor"),
            None,
            "test.action",
            &format!("res-{i}"),
            &format!("{{\"i\":{i}}}"),
        )
        .expect("audit");
    }
    let rows = IamStore::export_audit(&pg).expect("export");
    assert_eq!(rows.len(), 4);
    for pair in rows.windows(2) {
        assert_eq!(pair[1].prev_hash, pair[0].hash);
    }
    IamStore::verify_audit_chain(&pg).expect("chain ok");

    // Tamper a middle row with raw SQL — verification names the row.
    pg.with_client(|c| {
        Box::pin(async move {
            c.batch_execute("UPDATE iam_audit_log SET resource = 'rewritten' WHERE seq = 2")
                .await
                .map_err(storage_pg::pg_err)?;
            Ok(())
        })
    })
    .expect("tamper");
    match IamStore::verify_audit_chain(&pg) {
        Err(IamError::ChainBroken(seq, why)) => {
            assert_eq!(seq, 2);
            assert!(why.contains("hash"), "{why}");
        }
        other => panic!("expected ChainBroken, got {other:?}"),
    }
}

#[test]
fn budget_ledger_on_real_pg() {
    let Some(_) = pg_url() else {
        eprintln!("SKIPPED (no LBAP_TEST_PG_URL)");
        return;
    };
    let _guard = open_pg();
    let pg = PgStore::connect(&pg_url().unwrap()).expect("connect");
    let u = IamStore::create_user(&pg, "fin@pg", "F", None, false).expect("user");
    let team = IamStore::create_team(&pg, "finance-pg").expect("team");
    IamStore::record_usage(&pg, &u.id, Some(&team.id), "agent_tokens", 1200.0, "r1").expect("u1");
    IamStore::record_usage(&pg, &u.id, Some(&team.id), "agent_tokens", 800.0, "r2").expect("u2");
    IamStore::check_budget(&pg, &team.id, 0.0).expect("unset budget = unlimited");
    IamStore::set_budget(&pg, &team.id, 2000.0).expect("set");
    IamStore::check_budget(&pg, &team.id, 0.0).expect("at limit, zero projected");
    assert!(matches!(
        IamStore::check_budget(&pg, &team.id, 1.0).expect_err("over"),
        IamError::BudgetExceeded(_)
    ));
    assert!(matches!(
        IamStore::record_usage(&pg, &u.id, None, "quantum", 1.0, "").expect_err("bad kind"),
        IamError::InvalidScope(_)
    ));
}

#[test]
fn backup_restore_roundtrip_on_real_pg() {
    let Some(_) = pg_url() else {
        eprintln!("SKIPPED (no LBAP_TEST_PG_URL)");
        return;
    };
    let _guard = open_pg();
    let pg = PgStore::connect(&pg_url().unwrap()).expect("connect");
    let owner = IamStore::create_user(&pg, "o@pg", "O", Some("pw"), false).expect("owner");
    let team = IamStore::create_team(&pg, "snap-pg").expect("team");
    IamStore::add_member(&pg, &team.id, &owner.id, ROLE_OWNER).expect("member");
    let (_tok, plain) =
        IamStore::create_api_token(&pg, &owner.id, "runner", &["runs:read".to_string()], None)
            .expect("token");
    for i in 0..3 {
        IamStore::audit(
            &pg,
            Some(&owner.id),
            None,
            "test.loop",
            &format!("r{i}"),
            "{}",
        )
        .expect("audit");
    }
    let snapshot: IamSnapshot = IamStore::backup(&pg).expect("backup");
    assert_eq!(snapshot.users.len(), 1);
    assert_eq!(snapshot.audit.len(), 3);
    let json = serde_json::to_string(&snapshot).expect("json");

    // A SECOND, FRESH PostgreSQL database: restore there, chain verifies.
    let fresh_url = pg_url().unwrap();
    let fresh = PgStore::connect(&fresh_url).expect("connect fresh");
    fresh.migrate().expect("migrate fresh");
    fresh
        .with_client(|c| {
            Box::pin(async move {
                c.batch_execute(
                    "TRUNCATE iam_audit_log, iam_usage_ledger, iam_budgets, iam_api_tokens,
                             iam_memberships, iam_teams, iam_users CASCADE;
                     ALTER SEQUENCE iam_audit_log_seq_seq RESTART WITH 1;",
                )
                .await
                .map_err(storage_pg::pg_err)?;
                Ok(())
            })
        })
        .expect("truncate fresh");
    let parsed: IamSnapshot = serde_json::from_str(&json).expect("parse");
    let report = IamStore::restore(&fresh, &parsed).expect("restore");
    assert_eq!(report.users, 1);
    assert_eq!(report.audit_rows, 3);
    IamStore::verify_audit_chain(&fresh).expect("restored chain verifies");
    // Credentials survive: password AND plaintext token.
    assert!(IamStore::login_password(&fresh, "o@pg", "pw").is_ok());
    assert!(IamStore::authorize_api_token(&fresh, &plain, "runs:read").is_ok());

    // The restored store keeps APPENDING correctly (sequence was reset).
    IamStore::audit(&fresh, None, None, "post.restore", "fresh", "{}").expect("append");
    IamStore::verify_audit_chain(&fresh).expect("chain still ok after append");

    // Tampered snapshot is refused, never silently trusted.
    let mut bad = parsed.clone();
    bad.audit[0].action = "rewritten".to_string();
    let tampered = PgStore::connect(&fresh_url).expect("connect tampered target");
    tampered.migrate().expect("migrate");
    assert!(matches!(
        IamStore::restore(&tampered, &bad).expect_err("tampered restore"),
        IamError::ChainBroken(_, _)
    ));
}
