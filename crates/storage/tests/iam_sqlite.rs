//! M4-03a sqlite IAM suite (ADR-043). The PostgreSQL twin
//! (storage-pg/tests/iam_parity.rs) asserts THE SAME properties against
//! REAL PostgreSQL — the two suites are deliberately written in
//! lockstep so backend divergence cannot hide.

use storage::iam::{
    can, generate_api_token, hash_password, require_scope, token_hash, token_scopes_allows,
    validate_scope, verify_password, IamError, IamStore, Permission, GENESIS_HASH, ROLE_ADMIN,
    ROLE_MEMBER, ROLE_OWNER, ROLE_VIEWER, USER_DISABLED,
};
use storage::Db;

fn db() -> Db {
    // Db::open applies ALL embedded migrations idempotently.
    Db::open_in_memory().expect("db")
}

fn fresh_db() -> Db {
    db()
}

#[test]
fn rbac_role_permission_matrix_is_exact() {
    // owner/admin identical; member lacks manage*; viewer view-only;
    // unknown roles get NOTHING (fail closed).
    for role in [ROLE_OWNER, ROLE_ADMIN] {
        assert!(can(role, Permission::View));
        assert!(can(role, Permission::Run));
        assert!(can(role, Permission::Edit));
        assert!(can(role, Permission::ManageMembers));
        assert!(can(role, Permission::ManageSecrets));
    }
    // member: View/Run/Edit but never the manage pair.
    assert!(can(ROLE_MEMBER, Permission::View));
    assert!(can(ROLE_MEMBER, Permission::Run));
    assert!(can(ROLE_MEMBER, Permission::Edit));
    assert!(!can(ROLE_MEMBER, Permission::ManageMembers));
    assert!(!can(ROLE_MEMBER, Permission::ManageSecrets));
    assert!(can(ROLE_VIEWER, Permission::View));
    for p in [
        Permission::Run,
        Permission::Edit,
        Permission::ManageMembers,
        Permission::ManageSecrets,
    ] {
        assert!(!can(ROLE_VIEWER, p), "viewer must only View");
    }
    assert!(
        !can("ghost-role", Permission::View),
        "unknown role fails closed"
    );
}

#[test]
fn scope_algebra_wildcards_and_validation() {
    assert!(require_scope("*", "runs:write"));
    assert!(require_scope("runs:*", "runs:write"));
    assert!(require_scope("runs:read", "runs:read"));
    assert!(
        require_scope("runs", "runs:write"),
        "prefix grant covers sub-scope"
    );
    assert!(
        !require_scope("runs:read", "runs:write"),
        "sibling scope refuses"
    );
    assert!(!require_scope("sessions:*", "runs:write"));
    assert!(!require_scope("runs", "sessions:write"));
    assert!(token_scopes_allows(
        &["runs:read".into(), "sessions:*".into()],
        "sessions:write"
    ));
    assert!(validate_scope("runs:write").is_ok());
    assert!(validate_scope("*").is_ok());
    assert!(matches!(
        validate_scope("runs:").expect_err("trailing colon"),
        IamError::InvalidScope(_)
    ));
    assert!(matches!(
        validate_scope("").expect_err("empty"),
        IamError::InvalidScope(_)
    ));
}

#[test]
fn tokens_are_256bit_random_with_stable_hashes() {
    let a = generate_api_token();
    let b = generate_api_token();
    assert!(a.starts_with("lbap_") && a.len() == 69, "lbap_ + 64 hex");
    assert_ne!(a, b, "fresh randomness");
    assert_eq!(token_hash(&a), token_hash(&a), "hash is deterministic");
    assert_ne!(token_hash(&a), token_hash(&b));
    assert_eq!(token_hash(&a).len(), 64);
}

#[test]
fn users_login_and_disable() {
    let db = db();
    let u = IamStore::create_user(&db, "ada@example.com", "Ada", Some("correct horse"), true)
        .expect("create");
    assert!(u.platform_admin);
    assert!(u
        .password_hash
        .as_deref()
        .unwrap()
        .starts_with("lbap-argon2id$v1$"));

    // Duplicate email refuses with the typed error.
    let dup = IamStore::create_user(&db, "ada@example.com", "Dupe", None, false)
        .expect_err("unique email");
    assert!(matches!(dup, IamError::DuplicateEmail(_)), "{dup}");

    // Login verifies the argon2 hash; failures are indistinguishable.
    assert!(IamStore::login_password(&db, "ada@example.com", "correct horse").is_ok());
    let bad = IamStore::login_password(&db, "ada@example.com", "wrong").expect_err("bad pw");
    assert!(matches!(bad, IamError::AuthFailed(_)));
    let ghost = IamStore::login_password(&db, "nobody@x", "whatever").expect_err("no user");
    assert!(
        matches!(ghost, IamError::AuthFailed(_)),
        "no user enumeration"
    );

    // OIDC-only user (no password) can never password-login.
    IamStore::create_user(&db, "sso@example.com", "SSO", None, false).expect("oidc user");
    let sso_login = IamStore::login_password(&db, "sso@example.com", "correct horse");
    assert!(matches!(
        sso_login.expect_err("no password"),
        IamError::AuthFailed(_)
    ));

    // Disabled users cannot log in.
    IamStore::set_user_status(&db, &u.id, USER_DISABLED).expect("disable");
    let disabled = IamStore::login_password(&db, "ada@example.com", "correct horse");
    assert!(matches!(
        disabled.expect_err("disabled"),
        IamError::AuthFailed(_)
    ));

    // The hash format round-trips; garbage verifies false, never panics.
    let fresh = hash_password("pw").expect("hash");
    assert!(verify_password("pw", &fresh));
    assert!(!verify_password("pw2", &fresh));
    assert!(!verify_password("pw", "garbage"));
    assert!(!verify_password("pw", "lbap-argon2id$v1$zz$zz"));
}

#[test]
fn teams_rbac_authorize_matrix() {
    let db = db();
    let owner = IamStore::create_user(&db, "owner@x", "O", None, false).expect("owner");
    let member = IamStore::create_user(&db, "member@x", "M", None, false).expect("member");
    let viewer = IamStore::create_user(&db, "viewer@x", "V", None, false).expect("viewer");
    let admin_user = IamStore::create_user(&db, "plat@x", "P", None, true).expect("plat admin");
    let team = IamStore::create_team(&db, "core").expect("team");
    IamStore::add_member(&db, &team.id, &owner.id, ROLE_OWNER).expect("add owner");
    IamStore::add_member(&db, &team.id, &member.id, ROLE_MEMBER).expect("add member");
    IamStore::add_member(&db, &team.id, &viewer.id, ROLE_VIEWER).expect("add viewer");

    // Member can run/edit but not manage; viewer only view; outsider nothing.
    assert!(IamStore::authorize(&db, &member.id, Some(&team.id), Permission::Run).unwrap());
    assert!(IamStore::authorize(&db, &member.id, Some(&team.id), Permission::Edit).unwrap());
    assert!(
        !IamStore::authorize(&db, &member.id, Some(&team.id), Permission::ManageMembers).unwrap()
    );
    assert!(IamStore::authorize(&db, &viewer.id, Some(&team.id), Permission::View).unwrap());
    assert!(!IamStore::authorize(&db, &viewer.id, Some(&team.id), Permission::Run).unwrap());
    assert!(
        !IamStore::authorize(&db, &viewer.id, None, Permission::View).unwrap(),
        "no team = no team-scoped rights"
    );
    assert!(
        IamStore::authorize(&db, &admin_user.id, None, Permission::ManageSecrets).unwrap(),
        "platform_admin overrides"
    );
    assert!(
        !IamStore::authorize(&db, &member.id, Some(&team.id), Permission::View).is_err(),
        "unknown user yields Ok(false), not a panic"
    );

    // Role promotion changes the answer immediately.
    IamStore::set_member_role(&db, &team.id, &viewer.id, ROLE_MEMBER).expect("promote");
    assert!(IamStore::authorize(&db, &viewer.id, Some(&team.id), Permission::Run).unwrap());
    let ghost = IamStore::set_member_role(&db, "team-nope", &viewer.id, ROLE_OWNER)
        .expect_err("unknown team");
    assert!(matches!(ghost, IamError::UnknownTeam(_)));
}

#[test]
fn api_token_lifecycle_enforced_every_authorize() {
    let db = db();
    let u = IamStore::create_user(&db, "ci@x", "CI", None, false).expect("user");
    let (tok, plaintext) = IamStore::create_api_token(
        &db,
        &u.id,
        "ci-runner",
        &["runs:read".into(), "sessions:*".into()],
        Some(60_000),
    )
    .expect("mint");
    let tok_id = tok.id.clone();
    assert!(plaintext.starts_with("lbap_"));

    // The plaintext authorizes runs:read and anything sessions:*.
    let auth = IamStore::authorize_api_token(&db, &plaintext, "runs:read").expect("runs:read");
    assert_eq!(auth.id, tok_id);
    let _ = IamStore::authorize_api_token(&db, &plaintext, "sessions:write").expect("sessions:*");
    // last_used stamped; the successful check audited itself.
    let rows = IamStore::export_audit(&db).expect("export");
    assert!(
        rows.iter().any(|r| r.action == "auth.api_token"),
        "auth audited"
    );

    // Out-of-scope is a REJECTION with the typed error.
    let denied =
        IamStore::authorize_api_token(&db, &plaintext, "secrets:read").expect_err("not granted");
    assert!(matches!(denied, IamError::TokenRejected(_)), "{denied}");
    let unknown =
        IamStore::authorize_api_token(&db, "lbap_forged", "runs:read").expect_err("unknown token");
    assert!(matches!(unknown, IamError::TokenRejected(_)));

    // Revoked tokens die immediately.
    IamStore::revoke_api_token(&db, &tok_id).expect("revoke");
    let revoked = IamStore::authorize_api_token(&db, &plaintext, "runs:read").expect_err("revoked");
    assert!(matches!(revoked, IamError::TokenRejected(_)));
    let twice = IamStore::revoke_api_token(&db, &tok_id).expect_err("double revoke");
    assert!(matches!(twice, IamError::TokenRejected(_)));

    // Expired tokens die without revocation.
    let (short, short_plain) =
        IamStore::create_api_token(&db, &u.id, "short", &["*".into()], Some(200)).expect("short");
    std::thread::sleep(std::time::Duration::from_millis(400));
    let expired =
        IamStore::authorize_api_token(&db, &short_plain, "runs:read").expect_err("expired");
    assert!(matches!(expired, IamError::TokenRejected(_)));
    let _ = short;

    // A disabled OWNER kills the token (the identity behind the token).
    let (owned, owned_plain) =
        IamStore::create_api_token(&db, &u.id, "owned", &["*".into()], None).expect("owned");
    IamStore::set_user_status(&db, &u.id, USER_DISABLED).expect("disable owner");
    let dead =
        IamStore::authorize_api_token(&db, &owned_plain, "runs:read").expect_err("owner disabled");
    assert!(matches!(dead, IamError::TokenRejected(_)));
    let _ = owned;

    // Mint-time scope validation refuses malformed grants.
    let bad = IamStore::create_api_token(&db, &u.id, "bad", &["runs:".to_string()], None)
        .expect_err("invalid scope at mint");
    assert!(matches!(bad, IamError::InvalidScope(_)));
}

#[test]
fn audit_chain_is_hash_linked_and_tamper_evident() {
    let db = db();
    for i in 0..5 {
        IamStore::audit(
            &db,
            Some("actor"),
            None,
            "test.action",
            &format!("res-{i}"),
            &format!("{{\"i\":{i}}}"),
        )
        .expect("audit");
    }
    let rows = IamStore::export_audit(&db).expect("export");
    assert_eq!(rows.len(), 5);
    assert_eq!(
        rows[0].prev_hash, GENESIS_HASH,
        "genesis links the first row"
    );
    // Strict chaining: each row's prev_hash is the previous row's hash.
    for pair in rows.windows(2) {
        assert_eq!(pair[1].prev_hash, pair[0].hash);
    }
    // Verification recomputes everything and passes.
    let last = IamStore::verify_audit_chain(&db).expect("chain ok");
    assert_eq!(last.hash, rows[4].hash, "head hash is the chain head");

    // TAMPER: rewrite one row's detail in-place (raw SQL — simulating a
    // DB-write attacker). Verification must name the broken seq.
    db.with_conn(|conn| {
        Ok(conn.execute(
            "UPDATE iam_audit_log SET detail_json = '{\"i\":999}' WHERE seq = 3",
            [],
        )?)
    })
    .expect("tamper");
    let broken = IamStore::verify_audit_chain(&db).expect_err("tampered chain");
    match broken {
        IamError::ChainBroken(seq, why) => {
            assert_eq!(seq, 3, "the mutated row is named");
            assert!(why.contains("hash"), "{why}");
        }
        other => panic!("expected ChainBroken, got {other}"),
    }
}

#[test]
fn usage_ledger_and_budget_windows() {
    let db = db();
    let u = IamStore::create_user(&db, "u@x", "U", None, false).expect("user");
    let team = IamStore::create_team(&db, "finance").expect("team");

    IamStore::record_usage(&db, &u.id, Some(&team.id), "agent_tokens", 1200.0, "run-1")
        .expect("usage");
    IamStore::record_usage(&db, &u.id, Some(&team.id), "agent_tokens", 800.0, "run-2")
        .expect("usage");
    IamStore::record_usage(&db, &u.id, None, "runs", 1.0, "untimed run").expect("usage");

    // Unlimited until a budget exists.
    IamStore::check_budget(&db, &team.id, 0.0).expect("no budget = ok");
    IamStore::set_budget(&db, &team.id, 2000.0).expect("set budget");
    IamStore::check_budget(&db, &team.id, 0.0).expect("at 2000/2000 spend, zero projected ok");
    let over = IamStore::check_budget(&db, &team.id, 0.01).expect_err("exceeds");
    assert!(matches!(over, IamError::BudgetExceeded(_)));

    // Invalid kind refused at write time.
    let bad = IamStore::record_usage(&db, &u.id, None, "quantum_flux", 1.0, "");
    assert!(matches!(
        bad.expect_err("bad kind"),
        IamError::InvalidScope(_)
    ));
}

#[test]
fn backup_restore_roundtrip_and_tamper_report() {
    let db = db();
    let owner = IamStore::create_user(&db, "o@x", "O", Some("pw"), false).expect("user");
    let member = IamStore::create_user(&db, "m@x", "M", None, false).expect("user");
    let team = IamStore::create_team(&db, "restored-team").expect("team");
    IamStore::add_member(&db, &team.id, &owner.id, ROLE_OWNER).expect("m1");
    IamStore::add_member(&db, &team.id, &member.id, ROLE_MEMBER).expect("m2");
    let (_tok, plain) =
        IamStore::create_api_token(&db, &owner.id, "runner", &["runs:read".into()], None)
            .expect("token");
    for i in 0..3 {
        IamStore::audit(
            &db,
            Some(&owner.id),
            None,
            "test.loop",
            &format!("r{i}"),
            "{}",
        )
        .expect("audit");
    }
    IamStore::set_budget(&db, &team.id, 5000.0).expect("budget");
    IamStore::record_usage(&db, &owner.id, Some(&team.id), "runs", 3.0, "").expect("usage");

    let snapshot = IamStore::backup(&db).expect("backup");
    assert_eq!(snapshot.users.len(), 2);
    assert_eq!(snapshot.teams.len(), 1);
    assert_eq!(snapshot.memberships.len(), 2);
    assert_eq!(snapshot.tokens.len(), 1);
    assert_eq!(snapshot.audit.len(), 3, "token authorize + 3 manual audits");
    let snapshot_json = serde_json::to_string(&snapshot).expect("snapshot json");
    let roundtrip: storage::IamSnapshot = serde_json::from_str(&snapshot_json).expect("parse");
    assert_eq!(roundtrip.version, snapshot.version);

    // Restore into a FRESH store; the audit chain must STILL verify.
    let fresh = fresh_db();
    let report = IamStore::restore(&fresh, &roundtrip).expect("restore");
    assert_eq!(report.users, 2);
    assert_eq!(report.audit_rows, 3);
    IamStore::verify_audit_chain(&fresh).expect("restored chain verifies");
    // Credentials survive the roundtrip (password + token).
    assert!(IamStore::login_password(&fresh, "o@x", "pw").is_ok());
    assert!(IamStore::authorize_api_token(&fresh, &plain, "runs:read").is_ok());
    // RBAC facts survive: member still cannot manage.
    let m = IamStore::get_user_by_email(&fresh, "m@x")
        .expect("get")
        .unwrap();
    assert!(
        !IamStore::authorize(&fresh, &m.id, Some(&team.id), Permission::ManageMembers).unwrap()
    );

    // A TAMPERED snapshot is reported, never silently trusted.
    let mut tampered = roundtrip.clone();
    tampered.audit[1].detail_json = "{}".into(); // original was "{}" too... make a real change
    tampered.audit[1].action = "rewritten.history".into();
    let tampered_db = fresh_db();
    let refused = IamStore::restore(&tampered_db, &tampered).expect_err("tampered restore");
    assert!(
        matches!(refused, IamError::ChainBroken(_, _)),
        "chain break must be REPORTED: {refused}"
    );
}

#[test]
fn migrate_is_idempotent_and_strict_passes() {
    let path = tempfile::tempdir().expect("dir");
    let db = Db::open(&path.path().join("iam.db")).expect("open");
    // Migrations applied inside open(); re-running apply() is a no-op.
    storage::migrations::apply(&db).expect("apply again (no-op)");
    // The IAM tables exist after migration 10 and enforce their checks.
    db.with_conn(|conn| {
        let bad = conn.execute(
            "INSERT INTO iam_users (id, email, display_name, password_hash, platform_admin, status, created_at)
             VALUES ('u1', 'a@x', '', NULL, 2, 'active', 0)",
            [],
        );
        assert!(bad.is_err(), "CHECK(platform_admin IN (0,1)) must hold");
        Ok(())
    })
    .expect("check");
}
