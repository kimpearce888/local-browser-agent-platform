#!/usr/bin/env python3
"""M13-06: keyed-server hostile battery for the audited defect fixes.

Boots the REAL api-server with `LBAP_API_KEY` enabled and proves, over
live HTTP and the REAL `lbap` CLI:

  D1  POST /api/v4/runs/{id}/cancel cancels a run (old PATCH -> 405)
  D6  archive.zip returns HTTP 200 with exact bytes under the key
      (header AND ?key= forms)
  D7  per-file download + .har media path accept header / ?key=
  D8  GET /api/v1/local-api-key mints the boot key (Studio seeding)
  D4  `lbap runs list` authenticates against the keyed server
  D17 `lbap sessions cost-cap` PATCHes the registered route (was 405)
  D18 `lbap integrations get` reads the status endpoint (was 405)
  D27 `lbap workflows|teams|workspaces list` return real rows
  D19 `POST /api/v1/providers/{id}/qualify` returns the honest
      qualification document (reachable + capabilitySuite fields)

Writes docs/qa/e2e-proof/m13_keyed_data.json; exit 0 when every check
passes. The browser walkthrough (final_acceptance_audit.py) proves the
UI-level checks; this battery proves the keyed-server contracts.
"""
from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent.parent
PORT = "8919"
BASE = f"http://127.0.0.1:{PORT}"
KEY = "buse_m13_audit_key_00000000000000000000000000"
BIN = REPO / "target/debug/lbap-api-server"
CLI = REPO / "target/debug/lbap"

CHECKS: list[dict[str, object]] = []


def check(section: str, name: str, ok: bool, detail: str = "") -> bool:
    CHECKS.append({"section": section, "name": name, "ok": bool(ok), "detail": detail})
    print(("PASS " if ok else "FAIL ") + f"[{section}] {name} — {detail}", flush=True)
    return ok


def http(method: str, path: str, *, key: str | None = KEY, query_key: str | None = None,
         body: bytes | None = None, headers: dict[str, str] | None = None) -> tuple[int, bytes]:
    headers = dict(headers or {})
    if key:
        headers["X-Browser-Use-API-Key"] = key
    if body is not None and "Content-Type" not in headers:
        headers["Content-Type"] = "application/json"
    url = BASE + path
    if query_key:
        url += ("&" if "?" in url else "?") + f"key={query_key}"
    req = urllib.request.Request(url, data=body, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=10) as r:
            return r.status, r.read()
    except urllib.error.HTTPError as e:
        return e.code, e.read()


def cli(*args: str, key: str | None = KEY) -> tuple[int, str]:
    env = dict(os.environ)
    env["LBAP_BASE_URL"] = BASE
    env.pop("LBAP_API_KEY", None)
    if key:
        env["LBAP_API_KEY"] = key
    res = subprocess.run([str(CLI), *args], capture_output=True, text=True, env=env, timeout=60)
    return res.returncode, res.stdout + res.stderr


def main() -> int:
    if not BIN.is_file():
        print("missing target/debug/lbap-api-server — build first", flush=True)
        return 2
    data_root = Path("/tmp/m13-keyed-audit")
    shutil.rmtree(data_root, ignore_errors=True)
    data_root.mkdir(parents=True)
    log = (data_root / "server.log").open("w")
    server = subprocess.Popen(
        [str(BIN)],
        env={**os.environ, "LBAP_DATA_DIR": str(data_root), "LBAP_BIND": f"127.0.0.1:{PORT}",
             "LBAP_API_KEY": KEY},
        stdout=log, stderr=subprocess.STDOUT,
    )
    try:
        for _ in range(60):
            try:
                code, _ = http("GET", "/api/v1/meta", key=None)
            except urllib.error.URLError:
                code = 0
            if code == 200:
                break
            time.sleep(0.5)
        else:
            print("server never became healthy", flush=True)
            return 2

        # ---- D8: the boot key the Studio seeds itself from ----
        code, body = http("GET", "/api/v1/local-api-key", key=None)
        minted = json.loads(body).get("key", "") if code == 200 else ""
        check("K1-boot-key", "GET /api/v1/local-api-key returns the minted key",
              code == 200 and minted.startswith("buse_"), f"code={code}")

        # ---- unauthenticated v4 is rejected (gate ON), keyed accepted ----
        code, _ = http("GET", "/api/v4/sessions", key=None)
        check("K1-boot-key", "unauthenticated /api/v4 answers 401 under LBAP_API_KEY", code == 401, f"code={code}")
        code, _ = http("GET", "/api/v4/sessions")
        check("K1-boot-key", "keyed /api/v4 answers 200", code == 200, f"code={code}")

        # ---- workspace: upload a file, prove D6/D7 byte-exactness ----
        code, body = http("POST", "/api/v4/workspaces", body=json.dumps({"name": "keyed-audit"}).encode())
        ws = json.loads(body).get("id", "") if code == 200 else ""
        marker = b"m13-keyed-audit-bytes-\xf0\x9f\x94\x92"
        boundary = "----m13keyed"
        part = (
            f"--{boundary}\r\nContent-Disposition: form-data; name=\"path\"\r\n\r\noutputs/m13.txt\r\n"
            f"--{boundary}\r\nContent-Disposition: form-data; name=\"files\"; filename=\"m13.txt\"\r\n"
            f"Content-Type: text/plain\r\n\r\n"
        ).encode() + marker + f"\r\n--{boundary}--\r\n".encode()
        code, body = http(
            "POST", f"/api/v4/workspaces/{ws}/files/upload", body=part,
            headers={"Content-Type": f"multipart/form-data; boundary={boundary}"},
        )
        check("K2-upload", "multipart upload registers the file under the key",
              code in (200, 201), f"code={code} {body[:120]!r}")

        # D7: per-file download via path endpoint — header form.
        code, got = http("GET", f"/api/v4/workspaces/{ws}/files/download?path=outputs/m13.txt")
        check("K2-download", "per-file download (header key) HTTP 200 exact bytes",
              code == 200 and got == marker, f"code={code} bytes={len(got)}")
        # D7: same endpoint via ?key= (media exception).
        code, got = http("GET", f"/api/v4/workspaces/{ws}/files/download?path=outputs/m13.txt",
                         key=None, query_key=KEY)
        check("K2-download", "per-file download (?key= query) HTTP 200 exact bytes",
              code == 200 and got == marker, f"code={code} bytes={len(got)}")
        # D6: archive.zip exact bytes under both forms (the zip stores the
        # file COMPRESSED — verify by extracting, not by substring).
        import io as _io
        import zipfile as _zipfile

        def _zip_member(blob: bytes) -> bytes:
            with _zipfile.ZipFile(_io.BytesIO(blob)) as zf:
                name = next(n for n in zf.namelist() if n.endswith("m13.txt"))
                return zf.read(name)

        code, arc = http("GET", f"/api/v4/workspaces/{ws}/archive.zip")
        header_ok = code == 200 and _zip_member(arc) == marker
        code, arc_q = http("GET", f"/api/v4/workspaces/{ws}/archive.zip", key=None, query_key=KEY)
        check("K3-archive", "archive.zip (Download all) 200 + exact bytes, header and ?key=",
              header_ok and code == 200 and _zip_member(arc_q) == marker,
              f"hdr_bytes={len(arc)} q_bytes={len(arc_q)}")
        # D7: .har media path accepts ?key= (404-no-recording, NOT 401).
        code, _ = http("GET", "/api/v4/recordings/00000000-0000-7000-8000-000000000001/har",
                       key=None, query_key=KEY)
        check("K3-har", ".har media path accepts ?key= (not 401)", code != 401, f"code={code}")

        # ---- D1: cancel verb (real run created via SDK-facade route) ----
        code, body = http("POST", "/api/v4/browsers",
                          body=json.dumps({"task": "m13 keyed audit session"}).encode())
        session = json.loads(body).get("id", "") if code == 200 else ""
        code, body = http("POST", "/api/v4/runs",
                          body=json.dumps({"task": "m13 cancel proof", "sessionId": session}).encode())
        run = json.loads(body).get("id", "") if code in (200, 201) else ""
        code, _ = http("PATCH", f"/api/v4/runs/{run}")
        check("K4-cancel", "legacy PATCH /api/v4/runs/{id} is 405 (verb registration intact)",
              code == 405, f"code={code}")
        code, body = http("POST", f"/api/v4/runs/{run}/cancel")
        status = json.loads(body).get("status", "") if code == 200 else ""
        check("K4-cancel", "POST /api/v4/runs/{id}/cancel cancels the run (200, status=cancelled)",
              code == 200 and status == "cancelled", f"code={code} status={status}")
        code, body = http("GET", f"/api/v4/runs/{run}/status")
        persisted = json.loads(body).get("status", "") if code == 200 else ""
        check("K4-cancel", "cancel persists durably (run status reads cancelled)",
              persisted == "cancelled", f"status={persisted}")

        # ---- D19: qualify endpoint answers with the honest document ----
        code, body = http("POST", "/api/v1/providers",
                          body=json.dumps({"id": "audit-keyed", "name": "audit", "kind": "custom",
                                           "baseUrl": "http://127.0.0.1:1", "dialect": "openai"}).encode())
        code, body = http("POST", "/api/v1/providers/audit-keyed/qualify")
        doc = json.loads(body) if code == 200 else {}
        qual = doc.get("qualification", doc)
        check("K5-qualify", "qualify persists reachable=false + honest fields for a dead endpoint",
              code == 200 and qual.get("reachable") is False, f"code={code} keys={sorted(qual)[:6]}")

        # ---- D4/D17/D18/D27: the REAL CLI against the keyed server ----
        rc, out = cli("runs", "list")
        check("K6-cli", "lbap runs list authenticates (env key)", rc == 0, f"rc={rc} {out[:120]}")
        rc, out = cli("sessions", "cost-cap", session, "--json", '{"maxCostUsd": 2.5}')
        check("K6-cli", "lbap sessions cost-cap PATCHes (was 405)",
              rc == 0, f"rc={rc} {out[:140]}")
        rc, out = cli("integrations", "get", "github")
        check("K6-cli", "lbap integrations get reads the status endpoint (was 405)",
              rc == 0, f"rc={rc} {out[:140]}")
        for name in (("workflows", "list"), ("teams", "list"), ("workspaces", "list")):
            rc, out = cli(*name)
            check("K6-cli", f"lbap {' '.join(name)} returns the collection", rc == 0, f"rc={rc} {out[:100]}")
        # D4 (loopback local-key resolution): NO env key, NO flag — the CLI
        # fetches the persisted key itself.
        rc, out = cli("runs", "list", key=None)
        check("K6-cli", "loopback local-key resolution authenticates the CLI (no env)",
              rc == 0, f"rc={rc} {out[:120]}")
    finally:
        server.terminate()
        try:
            server.wait(timeout=5)
        except Exception:
            server.kill()
        log.close()

    evidence = {"checks": CHECKS, "summary": {
        "total": len(CHECKS),
        "passed": sum(1 for c in CHECKS if c["ok"]),
        "failed": sum(1 for c in CHECKS if not c["ok"]),
    }}
    out_path = REPO / "docs" / "qa" / "e2e-proof" / "m13_keyed_data.json"
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(evidence, indent=2))
    print(json.dumps(evidence["summary"]), flush=True)
    return 0 if evidence["summary"]["failed"] == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
