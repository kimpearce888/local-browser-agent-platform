#!/usr/bin/env python3
"""Download + boot a REAL S3 server (SeaweedFS 3.96, pinned release)
for the artifacts-s3 e2e tests. Writes the S3 endpoint to
/tmp/lbap-dev-s3.endpoint and the credentials to /tmp/lbap-dev-s3.env
(LBAP_TEST_S3_ENDPOINT / LBAP_TEST_S3_ACCESS_KEY / LBAP_TEST_S3_SECRET_KEY
/ LBAP_TEST_S3_BUCKET are the contract the Rust tests read, ADR-041).

SeaweedFS is the test server; MinIO is the documented deployment target
— both speak the same S3 REST surface this client implements.

Usage:
  python3 scripts/dev_s3.py &    # then read /tmp/lbap-dev-s3.env
"""
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.request

RELEASE_URL = (
    "https://github.com/seaweedfs/seaweedfs/releases/download/"
    "3.96/linux_amd64.tar.gz"
)
ACCESS_KEY = "lbap-test-access"
SECRET_KEY = "lbap-test-secret-0123456789abcdef"
BUCKET = "lbap-artifacts"
ENDPOINT = "http://127.0.0.1:8333"


def download_binary() -> str:
    cache = "/tmp/lbap-dev-s3-bin"
    binary = os.path.join(cache, "weed")
    if os.path.exists(binary):
        return binary
    os.makedirs(cache, exist_ok=True)
    tgz = os.path.join(cache, "seaweedfs.tar.gz")
    print(f"downloading {RELEASE_URL}", file=sys.stderr)
    urllib.request.urlretrieve(RELEASE_URL, tgz)
    with tarfile.open(tgz, "r:gz") as tar:
        for member in tar.getmembers():
            if member.name.endswith("/weed") or member.name == "weed":
                member.name = os.path.basename(member.name)
                tar.extract(member, cache)
                break
        else:
            print("weed binary not found in archive", file=sys.stderr)
            sys.exit(1)
    os.chmod(binary, 0o755)
    return binary


def main() -> None:
    # Write the contract file FIRST: if the server dies later, the CI
    # step fails on the cargo run with a visible connect error instead
    # of a confusing "env file missing" after a partial boot.
    with open("/tmp/lbap-dev-s3.env", "w") as fh:
        fh.write(
            f"LBAP_TEST_S3_ENDPOINT={ENDPOINT}\n"
            f"LBAP_TEST_S3_ACCESS_KEY={ACCESS_KEY}\n"
            f"LBAP_TEST_S3_SECRET_KEY={SECRET_KEY}\n"
            f"LBAP_TEST_S3_BUCKET={BUCKET}\n"
        )
    print(f"[dev_s3] contract written: {ENDPOINT} bucket={BUCKET}", flush=True)
    binary = download_binary()
    workdir = tempfile.mkdtemp(prefix="lbap-dev-s3-")
    env = dict(
        os.environ,
        WEED_ACCESS_KEY_ID=ACCESS_KEY,
        WEED_SECRET_ACCESS_KEY=SECRET_KEY,
    )
    # All-in-one `weed server` (master + volume + filer + embedded S3
    # on :8333, path-style ok). The S3 gateway sits ON TOP of the
    # filer — without -filer it answers 403 InvalidAccessKeyId forever
    # because identities never load (s3.go "wait to connect to filer").
    # S3 credentials in 3.96 are NOT CLI flags — they live in a JSON
    # config passed via -s3.config.
    s3_config_path = os.path.join(workdir, "s3.json")
    with open(s3_config_path, "w") as fh:
        import json
        # 3.96 schema (docs s3.json example): each identity carries a
        # "credentials" ARRAY of {accessKey, secretKey} — the legacy
        # flat "credential" string field is ignored, leaving an
        # identity with no keys (InvalidAccessKeyId on every signed
        # request; verified with an independent boto3 probe).
        json.dump({
            "identities": [{
                "name": ACCESS_KEY,
                "credentials": [{"accessKey": ACCESS_KEY, "secretKey": SECRET_KEY}],
                "actions": ["Admin", "Read", "Write", "List", "Tagging"],
            }]
        }, fh)
    proc = subprocess.Popen(
        [binary, "server", "-dir", workdir, "-ip", "127.0.0.1",
         "-master.port=9333", "-volume.port=8080",
         "-filer",
         "-s3", "-s3.port=8333", "-s3.config=" + s3_config_path],
        env=env,
        stdout=open(os.path.join(workdir, "weed.log"), "w"),
        stderr=subprocess.STDOUT,
    )
    # Readiness = the gateway actually SERVING: in 3.96 the embedded
    # S3 sits on the filer; the port binds EARLY while s3api is still
    # "wait to connect to filer" — and until the identity config is
    # loaded every signed request gets 403 InvalidAccessKeyId. So gate
    # on the LOG LINE "Loaded N identities from config file", not the
    # port. Without -filer the gateway waits forever.
    log_path = os.path.join(workdir, "weed.log")
    # The identity-config glog line is not printed at default
    # verbosity in 3.96; "Start Seaweed S3 API Server" is emitted AFTER
    # NewS3ApiServer() loaded the static config (identities live before
    # the listener serves), so that line IS the readiness signal. Filer
    # cold-start can take ~2 minutes (levelDB + master gRPC warmup).
    ready = False
    for i in range(600):
        if proc.poll() is not None:
            print(f"[dev_s3] weed exited early rc={proc.returncode}; log:",
                  file=sys.stderr)
            with open(log_path) as fh:
                sys.stderr.write(fh.read()[-4000:])
            sys.exit(1)
        try:
            with open(log_path) as fh:
                content = fh.read()
            if "Start Seaweed S3 API Server" in content:
                ready = True
                print(f"[dev_s3] S3 API server started after {i} polls",
                      flush=True)
                break
        except OSError:
            pass
        time.sleep(0.5)
    if not ready:
        print("[dev_s3] identities never loaded — log tail:", file=sys.stderr)
        with open(log_path) as fh:
            sys.stderr.write(fh.read()[-4000:])
        proc.terminate()
        sys.exit(1)
    with open("/tmp/lbap-dev-s3.endpoint", "w") as fh:
        fh.write(ENDPOINT)
    print("[dev_s3] ready", flush=True)
    try:
        proc.wait()
    except KeyboardInterrupt:
        proc.terminate()


if __name__ == "__main__":
    main()
