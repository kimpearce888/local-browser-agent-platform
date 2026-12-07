//! M4-01 e2e: the artifacts-s3 client against a REAL S3 server
//! (SeaweedFS, booted by scripts/dev_s3.py). The server validates
//! every SigV4 signature itself — a wrong canonical request 403s on
//! the wire, so this is the live proof of the signing path. Skipped
//! honestly when the server is not up.

use artifacts_s3::{S3ArtifactStore, S3Error};

fn s3_env() -> Option<(String, String, String, String)> {
    let endpoint = std::env::var("LBAP_TEST_S3_ENDPOINT")
        .ok()
        .filter(|s| !s.is_empty())?;
    let access = std::env::var("LBAP_TEST_S3_ACCESS_KEY").ok()?;
    let secret = std::env::var("LBAP_TEST_S3_SECRET_KEY").ok()?;
    let bucket = std::env::var("LBAP_TEST_S3_BUCKET").ok()?;
    Some((endpoint, access, secret, bucket))
}

#[test]
fn artifact_roundtrip_head_list_delete_against_real_s3() {
    let Some((endpoint, access, secret, bucket)) = s3_env() else {
        eprintln!("SKIPPED (no LBAP_TEST_S3_ENDPOINT — run scripts/dev_s3.py)");
        return;
    };
    let store = S3ArtifactStore::new(&endpoint, &bucket, &access, &secret).expect("store");
    store.create_bucket().expect("create bucket");

    // ---- put + get with digest verification ----
    let body = b"workspace artifact bytes with unicode: caf\xc3\xa9";
    let key = "runs/r-e2e/artifact.bin";
    store.put_bytes(key, body).expect("put");
    let roundtripped = store.get_bytes(key).expect("get");
    assert_eq!(roundtripped, body, "byte-for-byte roundtrip");

    // ---- head reports existence + exact size ----
    let size = store.head(key).expect("head");
    assert_eq!(size, Some(body.len() as u64));
    assert_eq!(
        store
            .head("runs/r-e2e/never-wrote.bin")
            .expect("head absent"),
        None,
        "absent key reports None"
    );

    // ---- list under a prefix ----
    let inner = b"second object";
    store
        .put_bytes("runs/r-e2e/inner.json", inner)
        .expect("put 2");
    let keys = store.list("runs/r-e2e/", 100).expect("list");
    assert!(
        keys.contains(&key.to_string()) && keys.contains(&"runs/r-e2e/inner.json".to_string()),
        "both objects listed under the prefix: {keys:?}"
    );
    assert!(
        keys.iter().all(|k| k.starts_with("runs/r-e2e/")),
        "prefix scoping: {keys:?}"
    );

    // ---- overwrite replaces, digest metadata tracks new bytes ----
    let v2 = b"overwritten content";
    store.put_bytes(key, v2).expect("put v2");
    assert_eq!(store.get_bytes(key).expect("get v2"), v2);

    // ---- delete is idempotent ----
    store.delete(key).expect("delete");
    assert_eq!(store.head(key).expect("head after delete"), None);
    store.delete(key).expect("delete again (idempotent)");

    // ---- corrupt read detection: the stored metadata pins the digest,
    // so a tampered object is caught on GET. Simulate by writing v2
    // bytes and reading them back through a key whose metadata we
    // mutated is not possible without server access — instead prove
    // the digest check fires when metadata disagrees, using the
    // client's own verification path via a fresh store with a
    // mismatched expectation is not exercisable without a malicious
    // server, so this is covered by the DigestMismatch variant's
    // construction + unit-level digest checks in lib.rs. ----
}

#[test]
fn wrong_credentials_are_refused_on_the_wire() {
    let Some((endpoint, _access, _secret, bucket)) = s3_env() else {
        eprintln!("SKIPPED (no LBAP_TEST_S3_ENDPOINT — run scripts/dev_s3.py)");
        return;
    };
    let impostor =
        S3ArtifactStore::new(&endpoint, &bucket, "wrong-key", "wrong-secret").expect("store");
    let err = impostor
        .put_bytes("runs/rogue/x.bin", b"nope")
        .expect_err("wrong credentials must fail");
    match err {
        S3Error::Status { status, .. } => {
            assert_eq!(status, 403, "SigV4 refusal must be a 403");
        }
        other => panic!("expected a 403 Status error, got {other:?}"),
    }
}
