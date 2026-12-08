//! ADR-050 (DEBT-04) PostgreSQL parity suite: THE SAME password
//! reset / email verification / rate-limiting properties as the
//! SQLite suite (crates/storage/tests/iam_adr050.rs), on REAL
//! PostgreSQL — backend divergence cannot hide (ADR-043 lockstep).

use std::sync::{Mutex, MutexGuard, OnceLock};

use storage::iam::{IamError, LOGIN_LIMIT, PASSWORD_RESET_LIMIT, PUBLIC_WINDOW_MS};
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

/// Connect + migrate + truncate EVERY iam table (the three new ADR-050
/// tables FIRST — they carry FKs into iam_users, so truncating users
/// alone would fail).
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

fn make_user(pg: &PgStore, email: &str, password: Option<&str>) -> String {
    let u = IamStore::create_user(pg, email, "U", password, false).expect("create user");
    u.id
}

#[test]
fn password_reset_flow_on_real_pg() {
    let Some(_) = pg_url() else {
        eprintln!("SKIPPED (no LBAP_TEST_PG_URL)");
        return;
    };
    let _guard = open_pg();
    let pg = PgStore::connect(&pg_url().unwrap()).expect("connect");
    let user = make_user(&pg, "reset@pg", Some("old-pw"));

    // Mint -> consume -> rotation is real.
    let token = IamStore::mint_password_reset(&pg, &user, 900_000).expect("mint");
    assert!(token.starts_with("lbap_rst_"));
    let email = IamStore::consume_password_reset(&pg, &token, "new-pw").expect("consume");
    assert_eq!(email, "reset@pg");
    assert!(IamStore::login_password(&pg, "reset@pg", "new-pw").is_ok());
    assert!(IamStore::login_password(&pg, "reset@pg", "old-pw").is_err());

    // Single use, expiry, unknown: the SAME generic rejection.
    let replay = IamStore::consume_password_reset(&pg, &token, "again");
    assert!(matches!(replay, Err(IamError::TokenRejected(_))));
    let tok2 = IamStore::mint_password_reset(&pg, &user, 1).expect("mint short");
    std::thread::sleep(std::time::Duration::from_millis(15));
    assert!(matches!(
        IamStore::consume_password_reset(&pg, &tok2, "x"),
        Err(IamError::TokenRejected(_))
    ));
    assert!(matches!(
        IamStore::consume_password_reset(&pg, "lbap_rst_deaddaedead", "x"),
        Err(IamError::TokenRejected(_))
    ));

    // Credential rotation on PG: API tokens die with the reset.
    let (_r, tok_api) =
        IamStore::create_api_token(&pg, &user, "t", &["api:read".into()], None).expect("api token");
    assert!(IamStore::authorize_api_token(&pg, &tok_api, "api:read").is_ok());
    let tok3 = IamStore::mint_password_reset(&pg, &user, 900_000).expect("mint");
    IamStore::consume_password_reset(&pg, &tok3, "pw3").expect("consume");
    assert!(matches!(
        IamStore::authorize_api_token(&pg, &tok_api, "api:read"),
        Err(IamError::TokenRejected(_))
    ));
}

#[test]
fn email_verification_state_machine_on_real_pg() {
    let Some(_) = pg_url() else {
        eprintln!("SKIPPED (no LBAP_TEST_PG_URL)");
        return;
    };
    let _guard = open_pg();
    let pg = PgStore::connect(&pg_url().unwrap()).expect("connect");
    let user = make_user(&pg, "verify@pg", None);

    let u0 = IamStore::get_user(&pg, &user)
        .expect("get")
        .expect("exists");
    assert!(u0.email_verified, "default verified (no lockout)");
    let token = IamStore::mint_email_verification(&pg, &user, 3_600_000).expect("mint");
    let u1 = IamStore::get_user(&pg, &user)
        .expect("get")
        .expect("exists");
    assert!(!u1.email_verified, "mint flips to pending");
    let email = IamStore::consume_email_verification(&pg, &token).expect("consume");
    assert_eq!(email, "verify@pg");
    let u2 = IamStore::get_user(&pg, &user)
        .expect("get")
        .expect("exists");
    assert!(u2.email_verified, "consume flips back");
    // Single use + unknown.
    assert!(matches!(
        IamStore::consume_email_verification(&pg, &token),
        Err(IamError::TokenRejected(_))
    ));
    assert!(matches!(
        IamStore::consume_email_verification(&pg, "lbap_vfy_deaddaedead"),
        Err(IamError::TokenRejected(_))
    ));
}

#[test]
fn login_rate_limit_and_audit_on_real_pg() {
    let Some(_) = pg_url() else {
        eprintln!("SKIPPED (no LBAP_TEST_PG_URL)");
        return;
    };
    let _guard = open_pg();
    let pg = PgStore::connect(&pg_url().unwrap()).expect("connect");
    let user = make_user(&pg, "stuffer@pg", Some("real-pw"));

    // LOGIN_LIMIT attempts pass the gate (failing on credentials);
    // attempt N+1 is RateLimited — even with the CORRECT password.
    for i in 0..LOGIN_LIMIT {
        let r = IamStore::login_password(&pg, "stuffer@pg", "wrong");
        assert!(
            matches!(r, Err(IamError::AuthFailed(_))),
            "attempt {i}: {r:?}"
        );
    }
    let over = IamStore::login_password(&pg, "stuffer@pg", "wrong");
    assert!(
        matches!(over, Err(IamError::RateLimited(_))),
        "got {over:?}"
    );
    let correct = IamStore::login_password(&pg, "stuffer@pg", "real-pw");
    assert!(matches!(correct, Err(IamError::RateLimited(_))));

    // The bucket is per-address.
    let _other = make_user(&pg, "innocent@pg", Some("pw"));
    assert!(IamStore::login_password(&pg, "innocent@pg", "pw").is_ok());

    // Global public bucket trips (the wire handlers put it front of
    // the consume paths).
    for _ in 0..PASSWORD_RESET_LIMIT {
        IamStore::rate_limit(
            &pg,
            "password-reset",
            PASSWORD_RESET_LIMIT,
            PUBLIC_WINDOW_MS,
        )
        .expect("within window");
    }
    let over2 = IamStore::rate_limit(
        &pg,
        "password-reset",
        PASSWORD_RESET_LIMIT,
        PUBLIC_WINDOW_MS,
    );
    assert!(matches!(over2, Err(IamError::RateLimited(ref b)) if b == "password-reset"));

    // Audit chain verifies across the operations.
    let _ = IamStore::audit(
        &pg,
        Some(&user),
        None,
        "iam.password_reset.minted",
        &format!("user:{user}"),
        "{}",
    )
    .expect("audit");
    let last = IamStore::verify_audit_chain(&pg).expect("chain");
    assert!(last.seq >= 1);
}
