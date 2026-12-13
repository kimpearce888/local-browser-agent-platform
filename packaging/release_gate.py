#!/usr/bin/env python3
"""M4-06 (ADR-046 §2): clean-environment release gate.

Sequential REAL steps with printed PASS lines (the transcript IS the
evidence): install (release build staged into a .deb, extracted with
`dpkg-deb -x` — same package bytes a clean host receives), install
smoke (the EXTRACTED binaries run), server bootstrap (health + local
API key + auth enforcement over live HTTP), wipe, uninstall.

Usage: python3 packaging/release_gate.py [--workdir /tmp/lbap-gate]
"""
from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PASS = "PASS"
API_PORT = "8918"  # gate-local; the audit uses 8917
BASE = f"http://127.0.0.1:{API_PORT}"


def step(name: str, t0: float) -> None:
    print(f"[{name}] done in {time.perf_counter() - t0:.2f}s  {PASS}", flush=True)


def run(cmd: list[str], **kw) -> subprocess.CompletedProcess:
    res = subprocess.run(cmd, capture_output=True, text=True, **kw)
    if res.returncode != 0:
        print(res.stdout[-2000:])
        print(res.stderr[-2000:])
        raise SystemExit(f"FAILED: {' '.join(cmd)}")
    return res


def http(url: str, key: str | None = None) -> tuple[int, str]:
    req = urllib.request.Request(url)
    if key:
        req.add_header("X-Browser-Use-API-Key", key)
    try:
        with urllib.request.urlopen(req, timeout=5) as r:
            return r.status, r.read().decode()
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode(errors="replace")
    except urllib.error.URLError:
        # Connection refused (server not bound yet) — the boot loop
        # retries; crashing on the first probe would defeat it.
        return 0, "" 


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--workdir", type=Path, default=Path("/tmp/lbap-gate"))
    args = ap.parse_args()
    work = args.workdir
    if work.exists():
        shutil.rmtree(work)
    work.mkdir(parents=True)

    cargo = os.environ.get("CARGO", "cargo")

    # ---- 1. install: release build -> stage -> .deb -> dpkg-deb -x ----
    t0 = time.perf_counter()
    run([cargo, "build", "--release", "--bin", "lbap-api-server", "--bin", "lbap", "--bin", "mcp-cli"], cwd=ROOT)
    target = ROOT / "target"
    # The gate tracks the release — the version comes from the workspace
    # Cargo.toml, never a hardcoded string.
    import tomllib

    with open(ROOT / "Cargo.toml", "rb") as fh:
        ws_version = tomllib.load(fh)["workspace"]["package"]["version"]
    stage = work / "stage"
    (stage / "usr/bin").mkdir(parents=True)
    (stage / "usr/lib/lbap/host_worker").mkdir(parents=True)
    (stage / "usr/share/doc/lbap").mkdir(parents=True)
    for b in ("lbap-api-server", "lbap", "mcp-cli"):
        shutil.copy2(target / "release" / b, stage / "usr/bin" / b)
        os.chmod(stage / "usr/bin" / b, 0o755)
    deb = work / f"lbap_{ws_version}_amd64.deb"
    build_deb = _load("build_deb")
    build_deb.build_deb(stage, deb, version=ws_version)
    build_deb.dpkg_deb_info(deb)  # real backend accepts it
    destdir = work / "destdir"
    destdir.mkdir()
    run(["dpkg-deb", "-x", str(deb), str(destdir)])
    step("1. install (release build + .deb + dpkg-deb -x)", t0)

    # ---- 2. install smoke: the EXTRACTED binaries run ----
    t0 = time.perf_counter()
    lbap_bin = destdir / "usr/bin/lbap"
    res = run([str(lbap_bin), "version"])
    assert '"version"' in res.stdout, res.stdout
    version_json = __import__("json").loads(res.stdout)
    assert version_json["version"] == ws_version, version_json
    api_bin = destdir / "usr/bin/lbap-api-server"
    assert api_bin.exists() and api_bin.stat().st_size > 1_000_000, "api-server binary suspiciously small"
    step(f"2. install smoke (extracted lbap version={ws_version}, api-server present)", t0)

    # ---- 3. bootstrap: REAL server boot + health + auth enforcement ----
    # The M11 lean-up deleted the SaaS IAM plane (`lbap iam` subcommands
    # are gone); bootstrap is now "the control plane boots and mints its
    # local key", verified over live HTTP against the EXTRACTED binary.
    t0 = time.perf_counter()
    data_dir = work / "lbap-data"
    data_dir.mkdir()
    server_log = (work / "api-server.log").open("w")
    server = subprocess.Popen(
        [str(api_bin)],
        env={
            **os.environ,
            "LBAP_DATA_DIR": str(data_dir),
            "LBAP_BIND": f"127.0.0.1:{API_PORT}",
        },
        stdout=server_log,
        stderr=subprocess.STDOUT,
    )
    try:
        for _ in range(60):
            code, body = http(f"{BASE}/api/v1/meta")
            if code == 200:
                break
            time.sleep(0.5)
        else:
            raise SystemExit(f"api-server never became healthy: {body[:400]}")
        meta = json.loads(body)
        assert meta.get("name") == "local-browser-agent-platform", meta
        code, key_body = http(f"{BASE}/api/v1/local-api-key")
        assert code == 200, (code, key_body[:200])
        # M13-01 (D5): the handler emits the key under "key"
        # (providers.rs get_local_api_key) — the old "api_key" lookup
        # always produced "" and failed the buse_ assert.
        key = json.loads(key_body).get("key", "")
        assert key.startswith("buse_"), key[:12]
        code, _ = http(f"{BASE}/api/v4/sessions")
        assert code == 401, f"unauthenticated /api/v4 must 401, got {code}"
        code, _ = http(f"{BASE}/api/v4/sessions", key=key)
        assert code == 200, f"keyed /api/v4 must 200, got {code}"
    finally:
        server.terminate()
        try:
            server.wait(timeout=10)
        except Exception:
            server.kill()
        server_log.close()
    step("3. bootstrap (health /api/v1/meta + local-api-key + 401/200 auth enforcement)", t0)

    # ---- 4. wipe: the data dir is plain files; a clean wipe reinstalls ----
    t0 = time.perf_counter()
    shutil.rmtree(data_dir)
    assert not data_dir.exists()
    step("4. wipe (state dir removed — no vault/audit artifacts remain)", t0)

    # ---- 5. uninstall ----
    t0 = time.perf_counter()
    shutil.rmtree(destdir)
    assert not (work / "destdir" / "usr" / "bin" / "lbap").exists()
    step("5. uninstall (DESTDIR removed, binary absent)", t0)

    # ---- 6. zero-stub & workspace hygiene smoke (M13-01 D5) ----
    # The old step referenced `policy-security --test m4_06_bench`, a
    # test target that does not exist (the gate could never pass). The
    # release gate now runs the REAL always-available hygiene gate the
    # CI zero-stub job runs, on the operator's machine.
    t0 = time.perf_counter()
    run([sys.executable, str(ROOT / "scripts" / "agent_status.py"), "--strict"], cwd=ROOT)
    step("6. hygiene smoke (agent_status.py --strict, zero-stub gate)", t0)

    print("RELEASE GATE: ALL STEPS PASSED")


def _load(name: str):
    import importlib.util

    spec = importlib.util.spec_from_file_location(name, ROOT / "packaging" / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


if __name__ == "__main__":
    main()
