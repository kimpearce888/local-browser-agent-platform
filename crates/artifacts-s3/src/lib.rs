//! LBAP v5.0 S3/MinIO-compatible artifact store (M4-01, ADR-041).
//!
//! A hand-rolled AWS Signature V4 client over the workspace's existing
//! `reqwest` (blocking, rustls) + `sha2` + `hmac` (+ `hex`). No aws-sdk:
//! the desktop-clean rule keeps heavy dependencies out, and SigV4 for a
//! fixed region/endpoint is small enough to own and test against a
//! REAL S3 server (SeaweedFS in dev/CI; MinIO is the deployment target
//! — both speak the same S3 REST surface). The signing implementation
//! is pinned by a CROSS-IMPLEMENTATION oracle: `scripts/sigv4_oracle.py`
//! computes the expected signature for a fixed scenario from the AWS
//! spec independently; the unit test asserts the Rust path produces
//! byte-identical output. And the server itself re-validates every
//! signature — a wrong canonical request 403s on the wire.
//!
//! Contract mirrors `storage::ArtifactStore`: `put_bytes` records the
//! sha256 in `x-amz-meta-sha256`, `get_bytes` verifies the digest on
//! read, `head` reports existence + size, `delete` is idempotent,
//! `list` is ListObjectsV2 with prefix + max-keys.

use hmac::{Hmac, KeyInit, Mac};
use reqwest::blocking::Client as HttpClient;
use reqwest::Method;
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, thiserror::Error)]
pub enum S3Error {
    #[error("http {status} from S3: {body}")]
    Status { status: u16, body: String },
    #[error("transport: {0}")]
    Transport(String),
    #[error("sha256 mismatch on GET: expected {expected}, got {actual}")]
    DigestMismatch { expected: String, actual: String },
    #[error("bucket name invalid: {0}")]
    BucketName(String),
}

impl From<reqwest::Error> for S3Error {
    fn from(e: reqwest::Error) -> Self {
        S3Error::Transport(e.to_string())
    }
}

/// Bucket names follow the S3 rules (lowercase, 3-63 chars, letters/
/// digits/hyphens, no leading/trailing hyphen). Validated client-side
/// so a misconfiguration fails BEFORE any network byte.
fn validate_bucket(bucket: &str) -> Result<(), S3Error> {
    let ok = (3..=63).contains(&bucket.len())
        && bucket
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !bucket.starts_with('-')
        && !bucket.ends_with('-');
    if ok {
        Ok(())
    } else {
        Err(S3Error::BucketName(bucket.to_string()))
    }
}

/// An S3-compatible artifact store bound to one endpoint + credentials.
#[derive(Clone)]
pub struct S3ArtifactStore {
    endpoint: String,
    bucket: String,
    access_key: String,
    secret_key: String,
    region: String,
    http: HttpClient,
}

impl S3ArtifactStore {
    /// `endpoint` is the S3 API root, e.g. `http://127.0.0.1:8333`
    /// (SeaweedFS) or `http://minio:9000`. Path-style addressing is
    /// always used (works for every self-hosted server and keeps
    /// DNS-free testing on loopback).
    pub fn new(
        endpoint: &str,
        bucket: &str,
        access_key: &str,
        secret_key: &str,
    ) -> Result<Self, S3Error> {
        validate_bucket(bucket)?;
        Ok(Self {
            endpoint: endpoint.trim_end_matches('/').to_string(),
            bucket: bucket.to_string(),
            access_key: access_key.to_string(),
            secret_key: secret_key.to_string(),
            region: "us-east-1".to_string(),
            http: HttpClient::new(),
        })
    }

    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    /// Store bytes at `key`. The sha256 digest is recorded in the
    /// `x-amz-meta-sha256` metadata header (and the signed payload
    /// hash), so server-side corruption and client-side bit rot are
    /// both detectable on read.
    pub fn put_bytes(&self, key: &str, bytes: &[u8]) -> Result<(), S3Error> {
        let meta = hex_encode(Sha256::digest(bytes));
        let req = self.sign_at(
            Method::PUT,
            key,
            "",
            bytes,
            &[("x-amz-meta-sha256", meta.as_str())],
            &amz_stamp_now(),
        )?;
        self.send(req)
    }

    /// Read bytes at `key` and verify the stored sha256 metadata.
    pub fn get_bytes(&self, key: &str) -> Result<Vec<u8>, S3Error> {
        let req = self.sign_at(Method::GET, key, "", b"", &[], &amz_stamp_now())?;
        let (status, headers, body) = self.send_with_meta(req)?;
        if status == 404 {
            return Err(S3Error::Status {
                status: 404,
                body: "no such key".into(),
            });
        }
        if !(200..300).contains(&status) {
            return Err(S3Error::Status {
                status,
                body: String::from_utf8_lossy(&body).to_string(),
            });
        }
        let expected = headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("x-amz-meta-sha256"))
            .map(|(_, v)| v.clone());
        if let Some(expected) = expected {
            let actual = hex_encode(Sha256::digest(&body));
            if actual != expected {
                return Err(S3Error::DigestMismatch { expected, actual });
            }
        }
        Ok(body)
    }

    /// HEAD: `Ok(Some(size))` when present, `Ok(None)` when absent.
    pub fn head(&self, key: &str) -> Result<Option<u64>, S3Error> {
        let req = self.sign_at(Method::HEAD, key, "", b"", &[], &amz_stamp_now())?;
        match self.send_with_meta(req) {
            Ok((200, headers, _)) => {
                let len = headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                    .and_then(|(_, v)| v.parse::<u64>().ok())
                    .unwrap_or(0);
                Ok(Some(len))
            }
            Ok((404, _, _)) => Ok(None),
            Ok((s, _, body)) => Err(S3Error::Status {
                status: s,
                body: String::from_utf8_lossy(&body).to_string(),
            }),
            Err(S3Error::Status { status: 404, .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// DELETE (idempotent: missing keys are not an error).
    pub fn delete(&self, key: &str) -> Result<(), S3Error> {
        let req = self.sign_at(Method::DELETE, key, "", b"", &[], &amz_stamp_now())?;
        let (status, _, body) = self.send_with_meta(req)?;
        if (200..300).contains(&status) || status == 404 {
            Ok(())
        } else {
            Err(S3Error::Status {
                status,
                body: String::from_utf8_lossy(&body).to_string(),
            })
        }
    }

    /// ListObjectsV2 under `prefix`, at most `max_keys` (server may
    /// clamp lower). Returns object keys.
    pub fn list(&self, prefix: &str, max_keys: u32) -> Result<Vec<String>, S3Error> {
        // The canonical query string must be alphabetical AND must be
        // byte-identical to what the URL carries — an empty `prefix=`
        // param gets normalized away by HTTP stacks, so it is omitted
        // entirely when empty (then re-signed to match).
        let mut query = format!("list-type=2&max-keys={max_keys}");
        if !prefix.is_empty() {
            query.push_str("&prefix=");
            query.push_str(&uri_encode(prefix, true));
        }
        let req = self.sign_at(Method::GET, "", &query, b"", &[], &amz_stamp_now())?;
        let (status, _, body) = self.send_with_meta(req)?;
        if status != 200 {
            return Err(S3Error::Status {
                status,
                body: String::from_utf8_lossy(&body).to_string(),
            });
        }
        parse_keys(&body)
    }

    /// Create the bucket (S3 PUT bucket). Idempotent: 409
    /// BucketAlreadyExists / BucketAlreadyOwnedByYou is success —
    /// the bucket namespace is global on self-hosted servers, so a
    /// re-run of the suite (or another agent) may have made it.
    pub fn create_bucket(&self) -> Result<(), S3Error> {
        let req = self.sign_at(Method::PUT, "", "", b"", &[], &amz_stamp_now())?;
        let (status, _, body) = self.send_with_meta(req)?;
        if (200..300).contains(&status) || status == 409 {
            Ok(())
        } else {
            Err(S3Error::Status {
                status,
                body: String::from_utf8_lossy(&body).to_string(),
            })
        }
    }

    // ---- SigV4 (AWS4-HMAC-SHA256, path-style, fixed region) ----

    /// Sign with an injected timestamp — the unit-testable core. A
    /// request has EITHER a key OR a query (never both): every S3 verb
    /// we use is one or the other.
    fn sign_at(
        &self,
        method: Method,
        key: &str,
        query: &str,
        body: &[u8],
        extra_headers: &[(&str, &str)],
        amz_date: &str,
    ) -> Result<SignedRequest, S3Error> {
        assert!(
            key.is_empty() || query.is_empty(),
            "S3 verbs use either a key or a query, never both"
        );
        let host = self
            .endpoint
            .split("//")
            .nth(1)
            .ok_or_else(|| S3Error::Transport(format!("bad endpoint {}", self.endpoint)))?
            .to_string();
        let payload_hash = hex_encode(Sha256::digest(body));

        let mut canonical_headers =
            format!("host:{host}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n");
        let mut names: Vec<String> = vec![
            "host".to_string(),
            "x-amz-content-sha256".to_string(),
            "x-amz-date".to_string(),
        ];
        let mut header_list: Vec<(String, String)> = vec![
            ("host".into(), host),
            ("x-amz-content-sha256".into(), payload_hash.clone()),
            ("x-amz-date".into(), amz_date.to_string()),
        ];
        for (k, v) in extra_headers {
            let lower = k.to_ascii_lowercase();
            canonical_headers.push_str(&format!("{lower}:{}\n", v.trim()));
            header_list.push((lower.clone(), v.to_string()));
            names.push(lower);
        }
        names.sort();
        names.dedup();
        let signed_names = names.join(";");
        // Spec: each header line ends with \n, plus the blank
        // separator line before SignedHeaders.
        let canonical_headers_block = format!("{canonical_headers}\n");

        // The canonical URI must be byte-identical to the path the
        // server receives: bucket-level QUERY ops (ListObjectsV2) ride
        // on "/{bucket}" (no trailing slash — that is the URL built
        // below), key-less PUT is "/{bucket}/", object ops are
        // "/{bucket}/{key}". A mismatch = SignatureDoesNotMatch on the
        // wire (caught live by the SeaweedFS e2e).
        let canonical_uri = if !query.is_empty() {
            format!("/{}", self.bucket)
        } else if key.is_empty() {
            format!("/{}/", self.bucket)
        } else {
            format!("/{}/{}", self.bucket, uri_encode(key, false))
        };
        let canonical_request = format!(
            "{method}\n{uri}\n{query}\n{headers_block}{signed_names}\n{payload_hash}",
            method = method.as_str(),
            uri = canonical_uri,
            headers_block = canonical_headers_block,
        );
        let scope = format!("{}/{}/s3/aws4_request", &amz_date[..8], self.region);
        let string_to_sign = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
            hex_encode(Sha256::digest(canonical_request.as_bytes()))
        );
        let signing_key = derive_signing_key(&self.secret_key, &amz_date[..8], &self.region);
        let signature = hex_encode(
            HmacSha256::new_from_slice(&signing_key)
                .expect("hmac accepts any key length")
                .chain_update(string_to_sign.as_bytes())
                .finalize()
                .into_bytes(),
        );

        let mut headers = header_list;
        headers.push((
            "authorization".to_string(),
            format!(
                "AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={}, Signature={}",
                self.access_key, scope, signed_names, signature
            ),
        ));
        let url = if query.is_empty() {
            format!("{}/{}/{}", self.endpoint, self.bucket, key)
        } else {
            format!("{}/{}?{}", self.endpoint, self.bucket, query)
        };
        Ok(SignedRequest {
            method,
            url,
            headers,
            body: body.to_vec(),
        })
    }

    fn send(&self, req: SignedRequest) -> Result<(), S3Error> {
        let (status, _, body) = self.send_with_meta(req)?;
        if (200..300).contains(&status) {
            Ok(())
        } else {
            Err(S3Error::Status {
                status,
                body: String::from_utf8_lossy(&body).to_string(),
            })
        }
    }

    fn send_with_meta(&self, req: SignedRequest) -> Result<RawResponse, S3Error> {
        let mut builder = self.http.request(req.method.clone(), &req.url);
        for (k, v) in &req.headers {
            builder = builder.header(k, v);
        }
        let resp = builder.body(req.body).send()?;
        let status = resp.status().as_u16();
        let headers = resp
            .headers()
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_string()))
            .collect();
        let body = resp.bytes()?.to_vec();
        Ok((status, headers, body))
    }
}

/// `(status, headers, body)` — the raw response triple.
type RawResponse = (u16, Vec<(String, String)>, Vec<u8>);

struct SignedRequest {
    method: Method,
    url: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

/// The SigV4 signing-key derivation: HMAC-SHA256 chain
/// AWS4<secret> -> date -> region -> "s3" -> "aws4_request".
fn derive_signing_key(secret: &str, date: &str, region: &str) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(format!("AWS4{secret}").as_bytes())
        .expect("hmac accepts any key length");
    mac.update(date.as_bytes());
    let mut out = mac.finalize().into_bytes().to_vec();
    for part in [region.as_bytes(), b"s3", b"aws4_request"] {
        let mut mac = HmacSha256::new_from_slice(&out).expect("hmac accepts any key length");
        mac.update(part);
        out = mac.finalize().into_bytes().to_vec();
    }
    out
}

fn hex_encode(bytes: impl AsRef<[u8]>) -> String {
    hex::encode(bytes)
}

fn uri_encode(s: &str, encode_slash: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            b'/' if !encode_slash => out.push('/'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// UTC stamp `YYYYMMDDTHHMMSSZ` without pulling chrono into the crate
/// (std-only; the civil-date algorithm is pinned by unit test).
fn amz_stamp_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock before 1970")
        .as_secs();
    let (y, m, d, h, mi, s) = civil_from_epoch(secs as i64);
    format!("{y:04}{m:02}{d:02}T{h:02}{mi:02}{s:02}Z")
}

fn civil_from_epoch(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    (
        y,
        m,
        d,
        (rem / 3600) as u32,
        ((rem % 3600) / 60) as u32,
        (rem % 60) as u32,
    )
}

/// Howard Hinnant's civil_from_days (public domain algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Pull `<Key>` values out of a ListObjectsV2 response.
fn parse_keys(xml: &[u8]) -> Result<Vec<String>, S3Error> {
    let text = String::from_utf8_lossy(xml);
    let mut keys = Vec::new();
    let mut rest = text.as_ref();
    while let Some(start) = rest.find("<Key>") {
        let after = &rest[start + 5..];
        let end = after
            .find("</Key>")
            .ok_or_else(|| S3Error::Transport("malformed ListBucketResult".into()))?;
        keys.push(after[..end].to_string());
        rest = &after[end + 6..];
    }
    Ok(keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "wJalrXUtnFEMI/K7MDENG+bPxRiCYEXAMPLEKEY";
    const ACCESS: &str = "lbap-access-key";
    const BUCKET: &str = "lbap-artifacts";
    const KEY: &str = "runs/r1/artifact.json";
    const AMZ_DATE: &str = "20261207T000000Z";
    const PAYLOAD: &[u8] = b"{\"bytes\": \"of-artifact\"}";

    /// CROSS-IMPLEMENTATION ORACLE: `scripts/sigv4_oracle.py` computes
    /// the expected values from the AWS spec independently in Python;
    /// the Rust path must produce byte-identical output. If either
    /// implementation drifts from SigV4, this fails.
    #[test]
    fn sigv4_matches_the_independent_python_oracle() {
        let store =
            S3ArtifactStore::new("http://127.0.0.1:8333", BUCKET, ACCESS, SECRET).expect("store");
        let meta_sha = hex_encode(Sha256::digest(PAYLOAD));
        let req = store
            .sign_at(
                Method::PUT,
                KEY,
                "",
                PAYLOAD,
                &[("x-amz-meta-sha256", meta_sha.as_str())],
                AMZ_DATE,
            )
            .expect("sign");
        let auth = &req
            .headers
            .iter()
            .find(|(k, _)| k == "authorization")
            .expect("auth header")
            .1;
        // The oracle's exact authorization header (printed by
        // scripts/sigv4_oracle.py — regenerate there if the scenario
        // changes; NEVER hand-edit the expected string here).
        assert_eq!(
            auth,
            "AWS4-HMAC-SHA256 Credential=lbap-access-key/20261207/us-east-1/s3/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date;x-amz-meta-sha256, Signature=63436ab69e2b9c04f48266d9103af8b9231fb1cc477f17e4ab9c97e3f705b573"
        );
    }

    #[test]
    fn signing_key_derivation_is_stable_per_date_and_region() {
        let k1 = derive_signing_key(SECRET, "20261207", "us-east-1");
        let k2 = derive_signing_key(SECRET, "20261208", "us-east-1");
        let k3 = derive_signing_key(SECRET, "20261207", "eu-west-2");
        assert_eq!(k1, derive_signing_key(SECRET, "20261207", "us-east-1"));
        assert_ne!(k1, k2, "date scope separates keys");
        assert_ne!(k1, k3, "region scope separates keys");
        assert_eq!(k1.len(), 32);
    }

    #[test]
    fn uri_encoding_follows_aws_rules() {
        assert_eq!(uri_encode("a/b c+d", false), "a/b%20c%2Bd");
        assert_eq!(uri_encode("a/b", true), "a%2Fb");
        assert_eq!(uri_encode("safe-_~.", false), "safe-_~.");
    }

    #[test]
    fn bucket_validation_fails_closed() {
        assert!(validate_bucket("lbap-artifacts").is_ok());
        assert!(validate_bucket("ab").is_err());
        assert!(validate_bucket("-bad").is_err());
        assert!(validate_bucket("bad-").is_err());
        assert!(validate_bucket("Bad_Upper").is_err());
        assert!(validate_bucket(&"x".repeat(64)).is_err());
    }

    #[test]
    fn civil_days_matches_known_dates() {
        // Numbers computed with python datetime (do not hand-edit):
        // (2026-12-07 - 1970-01-01).days = 20794; 2024-02-29 = 19782;
        // 2026-12-07T00:00:00Z = 1796601600 epoch seconds.
        assert_eq!(civil_from_days(20794), (2026, 12, 7));
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19782), (2024, 2, 29));
        assert_eq!(civil_from_epoch(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(civil_from_epoch(1_796_601_600), (2026, 12, 7, 0, 0, 0));
    }

    #[test]
    fn list_parser_pulls_keys() {
        let xml = br#"<ListBucketResult><Contents><Key>a/run.json</Key></Contents><Contents><Key>b.bin</Key></Contents></ListBucketResult>"#;
        assert_eq!(
            parse_keys(xml).expect("parse"),
            vec!["a/run.json".to_string(), "b.bin".to_string()]
        );
    }
}
