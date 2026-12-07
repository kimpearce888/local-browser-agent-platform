#!/usr/bin/env python3
"""Independent SigV4 oracle: computes the expected signature for the
artifacts-s3 Rust unit test using a from-spec Python implementation.
The Rust test asserts equality against THIS output — a genuine
cross-implementation check, not an invented vector (ADR-041).

Scenario: PUT /lbap-artifacts/runs/r1/artifact.json
endpoint http://127.0.0.1:8333, region us-east-1, fixed amz date.
"""
import hashlib
import hmac

SECRET = "wJalrXUtnFEMI/K7MDENG+bPxRiCYEXAMPLEKEY"
ACCESS = "lbap-access-key"
REGION = "us-east-1"
BUCKET = "lbap-artifacts"
KEY = "runs/r1/artifact.json"
AMZ_DATE = "20261207T000000Z"
DATE = "20261207"
PAYLOAD = b'{"bytes": "of-artifact"}'
META_SHA = hashlib.sha256(PAYLOAD).hexdigest()

payload_hash = hashlib.sha256(PAYLOAD).hexdigest()
canonical_headers = (
    f"host:127.0.0.1:8333\n"
    f"x-amz-content-sha256:{payload_hash}\n"
    f"x-amz-date:{AMZ_DATE}\n"
    f"x-amz-meta-sha256:{META_SHA}\n"
)
signed_headers = "host;x-amz-content-sha256;x-amz-date;x-amz-meta-sha256"
canonical_request = "\n".join([
    "PUT",
    f"/{BUCKET}/{KEY}",
    "",
    canonical_headers,
    signed_headers,
    payload_hash,
])
print("canonical_request:")
print(canonical_request)
print()
scope = f"{DATE}/{REGION}/s3/aws4_request"
string_to_sign = "\n".join([
    "AWS4-HMAC-SHA256",
    AMZ_DATE,
    scope,
    hashlib.sha256(canonical_request.encode()).hexdigest(),
])
print("string_to_sign:")
print(string_to_sign)
print()


def h(key: bytes, msg: bytes) -> bytes:
    return hmac.new(key, msg, hashlib.sha256).digest()


k = h(b"AWS4" + SECRET.encode(), DATE.encode())
k = h(k, REGION.encode())
k = h(k, b"s3")
k = h(k, b"aws4_request")
signature = hmac.new(k, string_to_sign.encode(), hashlib.sha256).hexdigest()
print("payload_hash =", payload_hash)
print("meta_sha256  =", META_SHA)
print("signature    =", signature)
print()
print("authorization header:")
print(
    f"AWS4-HMAC-SHA256 Credential={ACCESS}/{scope}, "
    f"SignedHeaders={signed_headers}, Signature={signature}"
)
