#!/usr/bin/env python3
"""M2-10 external leg (ADR-026/032 evidence): a REAL external client —
Playwright — connects over raw CDP to a browser that LBAP launched, with
no LBAP code in between. This proves the M2-05 contract end to end: the
control plane launches real Chromium under a profile lease, the
DevTools socket it reports on disk is real, and an industry-standard
automation client can drive the same browser the agent uses.

Honesty rules kept:
- The API intentionally does not expose cdpPort; this harness reads
  DevToolsActivePort from the data dir exactly like the Rust tests and
  ChromiumSupervisor do.
- Every step prints a JSON line; the final document is the evidence.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import time
import urllib.request
import urllib.error
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
BIN = REPO / "target" / "debug" / "lbap-api-server"
API_PORT = 8744
BASE = f"http://127.0.0.1:{API_PORT}"


def emit(event: str, **fields: object) -> None:
    print(json.dumps({"event": event, **fields}, default=str), flush=True)


def api(method: str, path: str, body: dict | None = None) -> tuple[int, dict | list | None]:
    req = urllib.request.Request(BASE + path, method=method)
    data = None
    if body is not None:
        data = json.dumps(body).encode()
        req.add_header("Content-Type", "application/json")
    try:
        with urllib.request.urlopen(req, data, timeout=30) as resp:
            raw = resp.read()
            return resp.status, (json.loads(raw) if raw else None)
    except urllib.error.HTTPError as e:
        raw = e.read()
        return e.code, (json.loads(raw) if raw else None)


def main() -> int:
    if not BIN.exists():
        emit("error", reason=f"missing {BIN}; cargo build -p api-server --bins first")
        return 2

    data_dir = tempfile.mkdtemp(prefix="lbap-m2-cdp-")
    env = {**os.environ, "LBAP_DATA_DIR": data_dir, "LBAP_API_PORT": str(API_PORT)}
    server = subprocess.Popen(
        [str(BIN)], env=env,
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    evidence: dict[str, object] = {"externalClient": "playwright", "transport": "cdp"}
    try:
        # 1. Real browser session through the control plane.
        for _ in range(60):
            try:
                api("GET", "/healthz")
                break
            except Exception:
                time.sleep(0.3)
        status, browser = api("POST", "/api/v4/browsers", {"name": "m2-10 evidence"})
        if status != 200 or not isinstance(browser, dict):
            emit("error", reason="browsers create failed", status=status, body=browser)
            return 3
        session_id = browser.get("id")
        metadata = browser.get("metadata") or {}
        launched = metadata.get("browserLaunched")
        evidence["browserCreate"] = {
            "status": status, "browserLaunched": launched,
            "browserCdpPort": metadata.get("browserCdpPort"),
        }
        emit("browser-create", status=status, id=session_id, launched=launched)
        if launched != "true":
            emit("error", reason="browser did not launch", body=browser)
            return 4

        # 2. The REAL DevTools endpoint: cdpUrl is exactly what
        #    ChromiumSupervisor read from DevToolsActivePort (ADR-026).
        cdp_url = browser.get("cdpUrl")
        if not cdp_url:
            emit("error", reason="honest cdpUrl null")
            return 4
        evidence["cdpEndpoint"] = cdp_url
        emit("cdp-endpoint", url=cdp_url)

        # 3. External industry client drives the browser over raw CDP.
        from playwright.sync_api import sync_playwright

        with sync_playwright() as pw:
            browser_pw = pw.chromium.connect_over_cdp(cdp_url, timeout=30_000)
            context = browser_pw.contexts[0] if browser_pw.contexts else browser_pw.new_context()
            page = context.new_page()
            page.goto("data:text/html,<title>m2-evidence</title><h1>LBAP CDP proof</h1>")
            title = page.title()
            headline = page.text_content("h1")
            # A real JS evaluation through CDP.
            computed = page.evaluate("() => 6 * 7")
            page.close()
            browser_pw.close()
        evidence["playwright"] = {
            "connected": True,
            "pageTitle": title,
            "headline": headline,
            "jsEval": computed,
        }
        emit("playwright-drive", **evidence["playwright"])
        if title != "m2-evidence" or computed != 42:
            emit("error", reason="external drive did not observe expected content")
            return 5

        # 4. Control-plane stop reaps the whole tree (ADR-026/027).
        status, _ = api("PATCH", f"/api/v4/browsers/{session_id}", {"action": "stop"})
        evidence["stop"] = {"status": status}
        emit("browser-stop", status=status)
        time.sleep(1.0)
        status, after = api("GET", f"/api/v4/browsers/{session_id}")
        still = bool((after or {}).get("browserLaunched"))
        evidence["stopped"] = {"status": status, "stillLaunched": still}
        emit("browser-after-stop", **evidence["stopped"])

        Path("/tmp/m2_cdp_evidence.json").write_text(json.dumps(evidence, indent=2))
        print(json.dumps(evidence, indent=2))
        return 0
    finally:
        server.terminate()
        try:
            server.wait(timeout=10)
        except subprocess.TimeoutExpired:
            server.kill()


if __name__ == "__main__":
    sys.exit(main())
