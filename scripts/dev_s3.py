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
    binary = download_binary()
    workdir = tempfile.mkdtemp(prefix="lbap-dev-s3-")
    env = dict(
        os.environ,
        WEED_ACCESS_KEY_ID=ACCESS_KEY,
        WEED_SECRET_ACCESS_KEY=SECRET_KEY,
    )
    # All-in-one `weed server` (master + volume + embedded S3 on
    # :8333, path-style ok). S3 credentials in 3.96 are NOT CLI flags —
    # they live in a JSON config passed via -s3.config.
    s3_config_path = os.path.join(workdir, "s3.json")
    with open(s3_config_path, "w") as fh:
        import json
        json.dump({
            "identities": [{
                "name": ACCESS_KEY,
                "credential": SECRET_KEY,
                "actions": ["Admin", "Read", "Write", "List", "Tagging"],
            }]
        }, fh)
    proc = subprocess.Popen(
        [binary, "server", "-dir", workdir, "-ip", "127.0.0.1",
         "-master.port=9333", "-volume.port=8080",
         "-s3", "-s3.port=8333", "-s3.config=" + s3_config_path],
        env=env,
        stdout=open(os.path.join(workdir, "weed.log"), "w"),
        stderr=subprocess.STDOUT,
    )
    # Wait for the S3 port to accept connections.
    import socket
    for _ in range(60):
        try:
            with socket.create_connection(("127.0.0.1", 8333), timeout=1):
                break
        except OSError:
            if proc.poll() is not None:
                print("weed exited early; see weed.log", file=sys.stderr)
                sys.exit(1)
            time.sleep(0.5)
    else:
        print("S3 port never came up", file=sys.stderr)
        proc.terminate()
        sys.exit(1)
    with open("/tmp/lbap-dev-s3.endpoint", "w") as fh:
        fh.write(ENDPOINT)
    with open("/tmp/lbap-dev-s3.env", "w") as fh:
        fh.write(
            f"LBAP_TEST_S3_ENDPOINT={ENDPOINT}\n"
            f"LBAP_TEST_S3_ACCESS_KEY={ACCESS_KEY}\n"
            f"LBAP_TEST_S3_SECRET_KEY={SECRET_KEY}\n"
            f"LBAP_TEST_S3_BUCKET={BUCKET}\n"
        )
    print(ENDPOINT, flush=True)
    print("LBAP dev S3 (SeaweedFS) up; env at /tmp/lbap-dev-s3.env", flush=True)
    try:
        proc.wait()
    except KeyboardInterrupt:
        proc.terminate()


if __name__ == "__main__":
    main()
