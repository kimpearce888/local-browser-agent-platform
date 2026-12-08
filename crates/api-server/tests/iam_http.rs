//! M5-01 (ADR-047): IAM REST auth layer — REAL HTTP end-to-end over the
//! actual control-plane router (`spawn_serve_with`): a real axum server
//! on a loopback port, a real sqlite IAM store in a temp data root,
//! real bearer tokens minted by the real store. No auth is faked.

use std::path::PathBuf;
use std::sync::Arc;

use reqwest::{Client, StatusCode};
use serde_json::json;

use api_server::queries::ControlPlaneConfig;
use storage::iam::IamStore;
use storage::Db;

struct Server {
    base: String,
    client: Client,
    db: Arc<Db>,
    admin_token: String,
    read_token: String,
    _dir: tempfile::TempDir,
}

async fn spawn(iam_required: bool) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let data_root: PathBuf = dir.path().to_path_buf();
    let db = Arc::new(Db::open(&data_root.join("control_plane.sqlite")).unwrap());
    storage::migrations::apply(&db).unwrap();

    // Seed the REAL IAM plane: a platform admin + a scoped non-admin,
    // tokens minted by the same store the CLI uses (ADR-043).
    let admin = IamStore::create_user(&db, "root@lbap.local", "Root", Some("pw"), true).unwrap();
    let user = IamStore::create_user(&db, "dev@lbap.local", "Dev", Some("pw"), false).unwrap();
    let (_, admin_plain) =
        IamStore::create_api_token(&db, &admin.id, "admin-token", &["*".to_string()], None)
            .unwrap();
    let (_, read_plain) = IamStore::create_api_token(
        &db,
        &user.id,
        "read-token",
        &["runs:read".to_string(), "api:read".to_string()],
        None,
    )
    .unwrap();

    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], 0));
    // Bind port 0 → the OS picks a free port; spawn_serve_with reports it.
    let bound = api_server::spawn_serve_with(addr, data_root.clone(), iam_required)
        .await
        .unwrap();
    Server {
        base: format!("http://{bound}"),
        client: Client::new(),
        db,
        admin_token: admin_plain,
        read_token: read_plain,
        _dir: dir,
    }
}

#[tokio::test]
async fn enforced_mode_full_matrix() {
    let s = spawn(true).await;

    // /healthz stays PUBLIC in enforced mode.
    let res = s
        .client
        .get(format!("{}/healthz", s.base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    // /api/v1/meta stays PUBLIC (setup surfaces need it pre-auth).
    let res = s
        .client
        .get(format!("{}/api/v1/meta", s.base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    // NO token -> 401 with a typed reason.
    let res = s
        .client
        .get(format!("{}/api/v1/runs", s.base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "no token must 401");
    let v: serde_json::Value = res.json().await.unwrap();
    assert_eq!(v["allowed"], json!(false));
    assert_eq!(v["needed_scope"], json!("runs:read"));

    // MALFORMED bearer (not lbap_-prefixed) -> 401 missing/malformed.
    let res = s
        .client
        .get(format!("{}/api/v1/runs", s.base))
        .header("authorization", "Bearer something-else")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

    // Valid admin token (`*` scope) -> 200.
    let res = s
        .client
        .get(format!("{}/api/v1/runs", s.base))
        .header("authorization", format!("Bearer {}", s.admin_token))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK, "admin token passes");

    // Valid token WITHOUT the write scope -> 403 naming the scope.
    let res = s
        .client
        .post(format!("{}/api/v1/runs", s.base))
        .header("authorization", format!("Bearer {}", s.read_token))
        .json(&json!({"task": "x"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN, "runs:read cannot POST");
    let v: serde_json::Value = res.json().await.unwrap();
    assert_eq!(v["reason"], json!("scope_denied"));
    assert_eq!(v["needed_scope"], json!("runs:write"));

    // Read scope on a read route -> 200.
    let res = s
        .client
        .get(format!("{}/api/v1/runs", s.base))
        .header("authorization", format!("Bearer {}", s.read_token))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK, "runs:read passes GET /runs");

    // Management surface with a NON-admin token -> 403 not_platform_admin
    // (the `iam:admin` scope gate would also refuse; this asserts the
    // scope path first: runs:read lacks iam:admin).
    let res = s
        .client
        .post(format!("{}/api/v1/iam/users", s.base))
        .header("authorization", format!("Bearer {}", s.read_token))
        .json(&json!({"email": "x@y"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    // Management surface with the admin token -> 201 (real user created).
    let res = s
        .client
        .post(format!("{}/api/v1/iam/users", s.base))
        .header("authorization", format!("Bearer {}", s.admin_token))
        .json(&json!({"email": "minted@lbap.local", "display_name": "Minted"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::CREATED, "admin mints a user");

    // Mint a token over HTTP with the admin token, then USE it.
    let minted_user = IamStore::get_user_by_email(&s.db, "minted@lbap.local")
        .unwrap()
        .expect("user exists");
    let res = s
        .client
        .post(format!("{}/api/v1/iam/tokens", s.base))
        .header("authorization", format!("Bearer {}", s.admin_token))
        .json(&json!({
            "user_id": minted_user.id,
            "name": "http-minted",
            "scopes": ["sessions:read"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::CREATED);
    let v: serde_json::Value = res.json().await.unwrap();
    let plaintext = v["plaintext"]
        .as_str()
        .expect("plaintext returned once")
        .to_string();

    let res = s
        .client
        .get(format!("{}/api/v1/sessions", s.base))
        .header("authorization", format!("Bearer {plaintext}"))
        .send()
        .await
        .unwrap();
    let body = res.text().await.unwrap();
    assert!(
        !body.contains("\"allowed\""),
        "HTTP-minted token refused: {body}"
    );
    // (status re-checked via a fresh request; the one above consumed the body)
    let res = s
        .client
        .get(format!("{}/api/v1/sessions", s.base))
        .header("authorization", format!("Bearer {plaintext}"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK, "HTTP-minted token works");

    // /api/v1/iam/me — whoami (scope api:read: the convention every
    // client token carries; ADR-047 3).
    let res = s
        .client
        .get(format!("{}/api/v1/iam/me", s.base))
        .header("authorization", format!("Bearer {}", s.read_token))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let v: serde_json::Value = res.json().await.unwrap();
    assert_eq!(v["user"]["email"], json!("dev@lbap.local"));
    assert_eq!(v["token"]["scopes"], json!(["runs:read", "api:read"]));

    // Revoked token -> 401 token_inactive (enforced at every authorize).
    IamStore::revoke_api_token(&s.db, v["token"]["id"].as_str().unwrap()).unwrap();
    let res = s
        .client
        .get(format!("{}/api/v1/runs", s.base))
        .header("authorization", format!("Bearer {}", s.read_token))
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        StatusCode::UNAUTHORIZED,
        "revoked token refused"
    );
    let v: serde_json::Value = res.json().await.unwrap();
    assert_eq!(v["reason"], json!("token_inactive"));

    // Audit chain: every authorize (allowed + refused) is recorded and
    // the chain still verifies.
    let res = s
        .client
        .get(format!("{}/api/v1/iam/audit/verify", s.base))
        .header("authorization", format!("Bearer {}", s.admin_token))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let v: serde_json::Value = res.json().await.unwrap();
    assert_eq!(v["ok"], json!(true), "audit chain verifies over HTTP");

    let rows = IamStore::export_audit(&s.db).unwrap();
    let authorizations = rows.iter().filter(|r| r.action == "iam.authorize").count();
    assert!(
        authorizations >= 8,
        "allowed AND refused decisions audited: got {authorizations}"
    );
    let refused = rows
        .iter()
        .filter(|r| r.action == "iam.authorize" && r.detail_json.contains("\"allowed\":false"))
        .count();
    assert!(refused >= 3, "refusals audited too: got {refused}");
}

#[tokio::test]
async fn default_mode_keeps_loopback_behavior() {
    let s = spawn(false).await;
    // Flag OFF: the pre-M5 behavior is preserved byte-for-byte — the
    // local UI and the SDK compat surface keep working unauthenticated.
    let res = s
        .client
        .get(format!("{}/api/v1/runs", s.base))
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        StatusCode::OK,
        "no token needed when flag off"
    );

    // BUT the management surface is ALWAYS enforced (ADR-047 §1): an
    // open API must never let strangers mint tokens or users.
    let res = s
        .client
        .post(format!("{}/api/v1/iam/tokens", s.base))
        .json(&json!({"user_id": "u", "name": "n", "scopes": ["*"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "no token");

    let res = s
        .client
        .post(format!("{}/api/v1/iam/tokens", s.base))
        .header("authorization", format!("Bearer {}", s.read_token))
        .json(&json!({"user_id": "u", "name": "n", "scopes": ["*"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN, "non-admin refused");

    // Admin token still governs the management surface in default mode.
    let res = s
        .client
        .get(format!("{}/api/v1/iam/audit/verify", s.base))
        .header("authorization", format!("Bearer {}", s.admin_token))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
}

#[tokio::test]
async fn disabled_user_token_refused() {
    let s = spawn(true).await;
    let user = IamStore::get_user_by_email(&s.db, "dev@lbap.local")
        .unwrap()
        .expect("dev user");
    IamStore::set_user_status(&s.db, &user.id, storage::iam::USER_DISABLED).unwrap();
    let res = s
        .client
        .get(format!("{}/api/v1/runs", s.base))
        .header("authorization", format!("Bearer {}", s.read_token))
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        StatusCode::UNAUTHORIZED,
        "owner-disabled token is refused at authorize"
    );
}

#[tokio::test]
async fn adr050_reset_verify_change_over_wire() {
    let s = spawn(true).await;
    let dev = IamStore::get_user_by_email(&s.db, "dev@lbap.local")
        .unwrap()
        .expect("dev user");
    let dev_id = dev.id;

    // 1) Admin mints a reset token (iam:admin). The plaintext is
    //    returned ONCE — the out-of-band contract (ADR-050 §1).
    let res = s
        .client
        .post(format!(
            "{}/api/v1/iam/users/{dev_id}/password-reset-token",
            s.base
        ))
        .header("authorization", format!("Bearer {}", s.admin_token))
        .json(&json!({"ttl_ms": 900_000}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::CREATED, "mint reset token");
    let token = res.json::<serde_json::Value>().await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    // 2) PUBLIC consumption: no credential, rotates the password.
    let res = s
        .client
        .post(format!("{}/api/v1/iam/password-reset", s.base))
        .json(&json!({"token": token, "new_password": "brand-new-pw"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK, "public consume");
    assert_eq!(
        res.json::<serde_json::Value>().await.unwrap()["email"],
        json!("dev@lbap.local")
    );

    // 3) Rotation is real: old password dead, new logs in (store side),
    //    and the dev API token was REVOKED by the reset.
    assert!(IamStore::login_password(&s.db, "dev@lbap.local", "pw").is_err());
    assert!(IamStore::login_password(&s.db, "dev@lbap.local", "brand-new-pw").is_ok());
    let res = s
        .client
        .get(format!("{}/api/v1/iam/me", s.base))
        .header("authorization", format!("Bearer {}", s.read_token))
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        StatusCode::UNAUTHORIZED,
        "reset revokes tokens"
    );

    // 4) Replay: same token -> generic 400 (no validity oracle).
    let res = s
        .client
        .post(format!("{}/api/v1/iam/password-reset", s.base))
        .json(&json!({"token": token, "new_password": "again-pw"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    // 5) Email verification: mint flips to pending; public consume
    //    flips back (ADR-050 §2).
    let res = s
        .client
        .post(format!(
            "{}/api/v1/iam/users/{dev_id}/email-verification-token",
            s.base
        ))
        .header("authorization", format!("Bearer {}", s.admin_token))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::CREATED, "mint verify token");
    let vtok = res.json::<serde_json::Value>().await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();
    let dev2 = IamStore::get_user_by_email(&s.db, "dev@lbap.local")
        .unwrap()
        .unwrap();
    assert!(!dev2.email_verified, "mint flips to pending");
    let res = s
        .client
        .post(format!("{}/api/v1/iam/email-verify", s.base))
        .json(&json!({"token": vtok}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let dev3 = IamStore::get_user_by_email(&s.db, "dev@lbap.local")
        .unwrap()
        .unwrap();
    assert!(dev3.email_verified, "consume flips back");

    // 6) Self-service change WITH the old credential (api:write): the
    //    admin changes their OWN password over the wire.
    let res = s
        .client
        .post(format!("{}/api/v1/iam/password", s.base))
        .header("authorization", format!("Bearer {}", s.admin_token))
        .json(&json!({"old_password": "pw", "new_password": "root-new-pw"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK, "self-service change");
    assert!(IamStore::login_password(&s.db, "root@lbap.local", "root-new-pw").is_ok());
    // Wrong old password -> 401.
    let res = s
        .client
        .post(format!("{}/api/v1/iam/password", s.base))
        .header("authorization", format!("Bearer {}", s.admin_token))
        .json(&json!({"old_password": "totally-wrong", "new_password": "x"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn public_reset_route_rate_limits_to_429() {
    let s = spawn(true).await;
    // The GLOBAL password-reset bucket (20/window): 20 garbage
    // attempts pass as 400 (generic token rejection), attempt 21 is a
    // REAL 429 with retry guidance (ADR-050 §3).
    for i in 0..20 {
        let res = s
            .client
            .post(format!("{}/api/v1/iam/password-reset", s.base))
            .json(&json!({"token": format!("lbap_rst_ghost{i:048}"), "new_password": "x"}))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "attempt {i}");
    }
    let res = s
        .client
        .post(format!("{}/api/v1/iam/password-reset", s.base))
        .json(&json!({"token": "lbap_rst_ghost21", "new_password": "x"}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "attempt 21 is 429"
    );
    let v: serde_json::Value = res.json().await.unwrap();
    assert_eq!(v["retry_after_ms"], json!(60_000));

    // The email-verify bucket is separate: still within its window.
    let res = s
        .client
        .post(format!("{}/api/v1/iam/email-verify", s.base))
        .json(&json!({"token": "lbap_vfy_ghost"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST, "separate bucket");
}

#[test]
fn config_defaults_resolve() {
    let _ = ControlPlaneConfig::from_env();
}
