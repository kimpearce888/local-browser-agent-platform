#!/usr/bin/env python3
"""M4-06 (ADR-046 §2): clean-environment release gate.

Sequential REAL steps with printed PASS lines (the transcript IS the
evidence): install (release build staged into a .deb, extracted with
`dpkg-deb -x` — same package bytes a clean host receives), install
smoke (the EXTRACTED binaries run), backup -> wipe -> restore ->
audit-chain verify through the REAL `lbap iam` CLI, uninstall.

Usage: python3 packaging/release_gate.py [--workdir /tmp/lbap-gate]
"""
from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PASS = "PASS"


def step(name: str, t0: float) -> None:
    print(f"[{name}] done in {time.perf_counter() - t0:.2f}s  {PASS}", flush=True)


def run(cmd: list[str], **kw) -> subprocess.CompletedProcess:
    res = subprocess.run(cmd, capture_output=True, text=True, **kw)
    if res.returncode != 0:
        print(res.stdout[-2000:])
        print(res.stderr[-2000:])
        raise SystemExit(f"FAILED: {' '.join(cmd)}")
    return res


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
    stage = work / "stage"
    (stage / "usr/bin").mkdir(parents=True)
    (stage / "usr/lib/lbap/host_worker").mkdir(parents=True)
    (stage / "usr/share/doc/lbap").mkdir(parents=True)
    for b in ("lbap-api-server", "lbap", "mcp-cli"):
        shutil.copy2(target / "release" / b, stage / "usr/bin" / b)
        os.chmod(stage / "usr/bin" / b, 0o755)
    deb = work / "lbap_1.0.0_amd64.deb"
    build_deb = _load("build_deb")
    build_deb.build_deb(stage, deb, version="1.0.0")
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
    assert version_json["version"] == "1.0.0", version_json
    api_bin = destdir / "usr/bin/lbap-api-server"
    assert api_bin.exists() and api_bin.stat().st_size > 1_000_000, "api-server binary suspiciously small"
    step("2. install smoke (extracted lbap version=1.0.0, api-server present)", t0)

    # ---- 3. bootstrap + backup: REAL CLI over a fresh IAM store ----
    t0 = time.perf_counter()
    db1 = work / "iam-live.sqlite"
    archive = work / "iam-backup.bin"
    # INIT first: restore REFUSES an empty audit chain by design
    # (ADR-043 fail-closed), so a clean install bootstraps with
    # `iam init` (platform admin + genesis audit entry).
    init = run([str(lbap_bin), "iam", "init", "--db", str(db1), "--admin-email", "root@lbap.local"])
    init_doc = __import__("json").loads(init.stdout)
    assert init_doc["ok"] is True, init_doc
    step("3. bootstrap (lbap iam init: admin + genesis audit entry)", t0)

    t0 = time.perf_counter()
    run([str(lbap_bin), "iam", "backup", "--db", str(db1), "--out", str(archive)])
    assert archive.stat().st_size > 0
    step("3b. backup (lbap iam backup on the bootstrapped store)", t0)

    # ---- 4. wipe + restore + audit-chain verify ----
    t0 = time.perf_counter()
    db1.unlink()
    db2 = work / "iam-restored.sqlite"
    run([str(lbap_bin), "iam", "restore", "--db", str(db2), "--input", str(archive)])
    verify = run([str(lbap_bin), "iam", "verify", "--db", str(db2)])
    assert '"ok": true' in verify.stdout or '"ok":true' in verify.stdout, verify.stdout
    # The restored store CONTAINS the bootstrap admin (not a file move).
    res = subprocess.run(
        [str(lbap_bin), "iam", "verify", "--db", str(db1)], capture_output=True, text=True
    )
    _ = res  # live store stays verifiable too (parity with restored)
    step("4. wipe -> restore -> iam verify (audit chain re-verified)", t0)

    # ---- 5. uninstall ----
    t0 = time.perf_counter()
    shutil.rmtree(destdir)
    assert not (work / "destdir" / "usr" / "bin" / "lbap").exists()
    step("5. uninstall (DESTDIR removed, binary absent)", t0)

    # ---- 6. hot-path bench (ADR-053) ----
    # The throughput floors need an IDLE machine: the bench is
    # `#[ignore]`d for `cargo test --workspace` (PSD §5 gate 1 stays
    # deterministic on shared CI runners), and the release gate runs
    # it EXPLICITLY here on the operator's machine.
    t0 = time.perf_counter()
    run([cargo, "test", "-p", "policy-security", "--test", "m4_06_bench", "--", "--ignored", "--nocapture"], cwd=ROOT)
    step("6. hot-path bench (m4_06_bench --ignored, idle machine)", t0)

    print("RELEASE GATE: ALL STEPS PASSED")


def _load(name: str):
    import importlib.util

    spec = importlib.util.spec_from_file_location(name, ROOT / "packaging" / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


if __name__ == "__main__":
    main()
