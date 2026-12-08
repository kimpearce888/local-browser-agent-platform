//! ADR-050 (DEBT-04) SQLite suite: password reset, email
//! verification, rate limiting — the honest OOB-free flows. The PG
//! twin (storage-pg/tests/iam_adr050.rs) asserts THE SAME properties
//! against real PostgreSQL, in the lockstep discipline of ADR-043.

use storage::iam::{
    generate_api_token, IamError, IamStore, EMAIL_VERIFY_LIMIT, LOGIN_LIMIT, LOGIN_WINDOW_MS,
    PASSWORD_RESET_LIMIT, PUBLIC_WINDOW_MS,
};
use storage::Db;

fn db() -> Db {
    Db::open_in_memory().expect("db")
}

fn make_user(db: &Db, email: &str, password: Option<&str>) -> String {
    let u = IamStore::create_user(db, email, "U", password, false).expect("create user");
    u.id
}

#[test]
fn password_reset_flow_single_use_expiry_and_rotation() {
    let db = db();
    let user = make_user(&db, "reset@x", Some("old-password-1"));

    // Happy path: mint -> consume -> new password logs in, old dies.
    let token = IamStore::mint_password_reset(&db, &user, 900_000).expect("mint");
    assert!(
        token.starts_with("lbap_rst_"),
        "reset token prefix: {token}"
    );
    assert_eq!(token.len(), 9 + 48, "192-bit token, 48 hex chars");
    let email = IamStore::consume_password_reset(&db, &token, "new-password-2").expect("consume");
    assert_eq!(email, "reset@x");
    let login = IamStore::login_password(&db, "reset@x", "new-password-2");
    assert!(login.is_ok(), "new password must log in");
    let bad = IamStore::login_password(&db, "reset@x", "old-password-1");
    assert!(
        matches!(bad, Err(IamError::AuthFailed(_))),
        "old password dead"
    );

    // Single use: the SAME token replays into a generic rejection.
    let replay = IamStore::consume_password_reset(&db, &token, "third-password-3");
    assert!(
        matches!(replay, Err(IamError::TokenRejected(_))),
        "replay must be rejected, got {replay:?}"
    );
    // ... and the password did NOT change (no partial effect).
    assert!(IamStore::login_password(&db, "reset@x", "new-password-2").is_ok());

    // Expiry: a tiny TTL token dies the same generic way.
    let token2 = IamStore::mint_password_reset(&db, &user, 1).expect("mint short");
    std::thread::sleep(std::time::Duration::from_millis(15));
    let expired = IamStore::consume_password_reset(&db, &token2, "nope-4");
    assert!(matches!(expired, Err(IamError::TokenRejected(_))));

    // Unknown token: same generic rejection (no validity oracle).
    let ghost = IamStore::consume_password_reset(&db, "lbap_rst_deaddaedead", "nope-5");
    assert!(matches!(ghost, Err(IamError::TokenRejected(_))));

    // Unknown user cannot mint.
    let nomint = IamStore::mint_password_reset(&db, "user-ghost", 900_000);
    assert!(matches!(nomint, Err(IamError::UnknownUser(_))));
}

#[test]
fn password_reset_revokes_every_api_token() {
    let db = db();
    let user = make_user(&db, "rotate@x", Some("pw-1"));

    // Two live API tokens for this user.
    let (_r1, t1) =
        IamStore::create_api_token(&db, &user, "t1", &["api:read".to_string()], None).expect("t1");
    let (_r2, t2) =
        IamStore::create_api_token(&db, &user, "t2", &["api:read".to_string()], None).expect("t2");
    assert!(
        IamStore::authorize_api_token(&db, &t1, "api:read").is_ok(),
        "t1 live"
    );
    assert!(
        IamStore::authorize_api_token(&db, &t2, "api:read").is_ok(),
        "t2 live"
    );

    // Reset: credential rotation must take BOTH tokens with it —
    // a reset that leaves old tokens valid is half a reset (ADR-050).
    let token = IamStore::mint_password_reset(&db, &user, 900_000).expect("mint");
    IamStore::consume_password_reset(&db, &token, "pw-2").expect("consume");
    assert!(
        matches!(
            IamStore::authorize_api_token(&db, &t1, "api:read"),
            Err(IamError::TokenRejected(_))
        ),
        "t1 must be revoked by the reset"
    );
    assert!(
        matches!(
            IamStore::authorize_api_token(&db, &t2, "api:read"),
            Err(IamError::TokenRejected(_))
        ),
        "t2 must be revoked by the reset"
    );
}

#[test]
fn email_verification_state_machine() {
    let db = db();
    let user = make_user(&db, "verify@x", None);

    // Default: admin-created users are VERIFIED (the admin vouches;
    // no silent lockout — ADR-050 §2).
    let u0 = IamStore::get_user(&db, &user)
        .expect("get")
        .expect("exists");
    assert!(u0.email_verified, "default must be verified");

    // Mint: the explicit act of flipping to PENDING.
    let token = IamStore::mint_email_verification(&db, &user, 3_600_000).expect("mint");
    assert!(token.starts_with("lbap_vfy_"), "verification token prefix");
    let u1 = IamStore::get_user(&db, &user)
        .expect("get")
        .expect("exists");
    assert!(!u1.email_verified, "mint flips to pending");

    // Consume: flips back to verified.
    let email = IamStore::consume_email_verification(&db, &token).expect("consume");
    assert_eq!(email, "verify@x");
    let u2 = IamStore::get_user(&db, &user)
        .expect("get")
        .expect("exists");
    assert!(u2.email_verified, "consume flips to verified");

    // Single use + expiry + unknown: same generic rejection.
    let replay = IamStore::consume_email_verification(&db, &token);
    assert!(matches!(replay, Err(IamError::TokenRejected(_))));
    let token2 = IamStore::mint_email_verification(&db, &user, 1).expect("mint short");
    std::thread::sleep(std::time::Duration::from_millis(15));
    let expired = IamStore::consume_email_verification(&db, &token2);
    assert!(matches!(expired, Err(IamError::TokenRejected(_))));
    let ghost = IamStore::consume_email_verification(&db, "lbap_vfy_deaddaedead");
    assert!(matches!(ghost, Err(IamError::TokenRejected(_))));
}

#[test]
fn login_rate_limit_really_rejects_and_recovers() {
    let db = db();
    let _user = make_user(&db, "stuffer@x", Some("real-password"));
    let bucket = "login:stuffer@x".to_string();

    // The store's login path limits EVERY attempt (success or failure
    // — the point is bounding Argon2id work per address, ADR-050 §3).
    // Attempts 1..=10 passed the gate (they failed on credentials —
    // generic auth error), attempt 11 hits the LIMIT.
    let mut last_auth_failed = false;
    for _ in 0..LOGIN_LIMIT {
        last_auth_failed = matches!(
            IamStore::login_password(&db, "stuffer@x", "wrong-guess"),
            Err(IamError::AuthFailed(_))
        );
    }
    assert!(
        last_auth_failed,
        "attempts up to the limit fail on credentials"
    );
    let over = IamStore::login_password(&db, "stuffer@x", "wrong-guess");
    assert!(
        matches!(over, Err(IamError::RateLimited(ref b)) if b.contains("stuffer@x")),
        "attempt 11 must be rate limited, got {over:?}"
    );
    // Even the CORRECT password is now refused — the gate bounds the
    // address, not the credential.
    let correct = IamStore::login_password(&db, "stuffer@x", "real-password");
    assert!(matches!(correct, Err(IamError::RateLimited(_))));

    // The bucket is address-scoped: a different address is untouched.
    let _other = make_user(&db, "innocent@x", Some("pw"));
    assert!(IamStore::login_password(&db, "innocent@x", "pw").is_ok());

    // Fixed windows expire lazily: force-expire by rewriting the
    // window start, then the address recovers.
    db.with_conn(|conn| {
        conn.execute(
            "UPDATE iam_rate_limits SET window_start = 0 WHERE bucket = ?1",
            [&bucket],
        )
        .map_err(|e| storage::StorageError::Invariant(e.to_string()))?;
        Ok(())
    })
    .expect("expire window");
    assert!(
        IamStore::login_password(&db, "stuffer@x", "real-password").is_ok(),
        "after the window expires the address recovers"
    );
    let _ = LOGIN_WINDOW_MS;
}

#[test]
fn global_buckets_bound_the_public_routes() {
    let db = db();
    let user = make_user(&db, "pub@x", Some("pw"));

    // ADR-050 §4 wires the PUBLIC buckets in the API handlers, front
    // of the consume path (see the wire test in api-server). At the
    // store level the primitive is honest on its own: the GLOBAL
    // password-reset bucket (20 per window, shared across ALL callers
    // — an attacker cannot per-address parallelize) really trips.
    for _ in 0..PASSWORD_RESET_LIMIT {
        IamStore::rate_limit(
            &db,
            "password-reset",
            PASSWORD_RESET_LIMIT,
            PUBLIC_WINDOW_MS,
        )
        .expect("within the window");
    }
    let over = IamStore::rate_limit(
        &db,
        "password-reset",
        PASSWORD_RESET_LIMIT,
        PUBLIC_WINDOW_MS,
    );
    assert!(
        matches!(over, Err(IamError::RateLimited(ref b)) if b == "password-reset"),
        "global bucket must trip, got {over:?}"
    );
    // A second bucket is untouched (per-bucket isolation).
    assert!(
        IamStore::rate_limit(&db, "email-verify", EMAIL_VERIFY_LIMIT, PUBLIC_WINDOW_MS).is_ok()
    );
    // A fresh, valid token still CONSUMES once the window passes —
    // store-level consume has no rate limit of its own (the wire gate
    // owns it), so recovery is real, not a permanent lockout.
    db.with_conn(|conn| {
        conn.execute(
            "UPDATE iam_rate_limits SET window_start = 0 WHERE bucket = 'password-reset'",
            [],
        )
        .map_err(|e| storage::StorageError::Invariant(e.to_string()))?;
        Ok(())
    })
    .expect("expire window");
    let tok = IamStore::mint_password_reset(&db, &user, 900_000).expect("mint");
    assert!(
        IamStore::consume_password_reset(&db, &tok, "pw-later").is_ok(),
        "after the window the flow recovers"
    );
}

#[test]
fn audit_chain_survives_adr050_operations() {
    let db = db();
    let user = make_user(&db, "audit@x", Some("pw"));
    let token = IamStore::mint_password_reset(&db, &user, 900_000).expect("mint");
    IamStore::consume_password_reset(&db, &token, "pw-new").expect("consume");
    let _ = IamStore::audit(
        &db,
        Some(&user),
        None,
        "iam.password_reset.minted",
        &format!("user:{user}"),
        "{}",
    )
    .expect("audit");
    // The chain verifies end to end (ADR-043 format untouched).
    let last = IamStore::verify_audit_chain(&db).expect("chain");
    assert!(last.seq >= 1, "audit rows exist: {}", last.seq);
    let _ = generate_api_token();
}
