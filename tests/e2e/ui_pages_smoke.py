#!/usr/bin/env python3
"""M9-01/M9-02 wire smoke — the new control-plane pages against a REAL
server (real Chromium, real sqlite, real secrets vault).

Gated like the other e2e assets (needs a compiled binary + Chromium):
    LBAP_UI_SMOKE=1 python3 tests/e2e/ui_pages_smoke.py
Env: LBAP_API_PORT (default 8917), LBAP_CHROMIUM_PATH (default: discover
under $LBAP_CFT_CACHE or $HOME/.cache/lbap-browsers), LBAP_CFT_CACHE.

Covers, per page: real loading/error/empty/data states, REAL form
submissions against the real routes, honest fail-closed IAM 401s
(modeled as EXPECTED-401 like the SDK harness's EXPECTED-FAIL rows),
zero unexpected console errors, zero unexpected 4xx/5xx.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
PORT = os.environ.get("LBAP_API_PORT", "8917")
BASE = f"http://127.0.0.1:{PORT}"


def discover_chrome() -> Path:
    env = os.environ.get("LBAP_CHROMIUM_PATH")
    if env:
        return Path(env)
    for root in (os.environ.get("LBAP_CFT_CACHE", ""), str(Path.home() / ".cache/lbap-browsers")):
        if not root:
            continue
        hits = sorted(Path(root).glob("chromium-*/chrome-linux64/chrome"))
        if hits:
            return hits[-1]
    raise SystemExit("no Chromium found — set LBAP_CHROMIUM_PATH")


def wait_http(url: str, timeout: float = 60.0) -> bool:
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            with urllib.request.urlopen(url, timeout=2) as r:
                if r.status < 500:
                    return True
        except Exception:
            time.sleep(0.4)
    return False


def main() -> int:
    chrome = discover_chrome()
    data_root = Path(tempfile.mkdtemp(prefix="ui-smoke-")) / "data"
    env = dict(os.environ)
    env.update(
        {
            "LBAP_API_PORT": PORT,
            "LBAP_DATA_DIR": str(data_root),
            "LBAP_BROWSERS_DIR": str(data_root / "browsers"),
            "LBAP_CHROMIUM_PATH": str(chrome),
            "LBAP_UI_DIST": str(REPO / "ui" / "dist"),
            "LBAP_VAULT_PASSPHRASE": "ui-smoke-vault",
        }
    )
    log = tempfile.NamedTemporaryFile(prefix="ui-smoke-server-", suffix=".log", delete=False)
    log.close()
    server = subprocess.Popen(
        [str(REPO / "target" / "debug" / "lbap-api-server")],
        env=env,
        cwd=str(REPO),
        stdout=open(log.name, "w"),
        stderr=subprocess.STDOUT,
        text=True,
    )
    console_errors: list[str] = []
    bad_responses: list[str] = []
    findings: list[str] = []
    expected_401_hits: list[str] = []
    # The Audit & IAM page PROVES the fail-closed gate by rendering the
    # 401s of /api/v1/iam/me + /api/v1/iam/audit/verify (tokenless UI) —
    # those two are EXPECTED-401. Any OTHER 4xx/5xx is a failure.
    expected_401 = {f"{BASE}/api/v1/iam/me", f"{BASE}/api/v1/iam/audit/verify"}
    try:
        try:
            urllib.request.urlopen(f"{BASE}/api/v1/meta", timeout=2)
            raise SystemExit(f"port {PORT} busy — kill the stale server first")
        except SystemExit:
            raise
        except Exception:
            pass
        if not wait_http(f"{BASE}/api/v1/meta"):
            print(Path(log.name).read_text(errors="replace")[-1500:])
            raise SystemExit("api-server did not come up")

        from playwright.sync_api import sync_playwright

        def api(method: str, path: str, body: dict | None = None) -> dict:
            req = urllib.request.Request(
                f"{BASE}{path}",
                data=None if body is None else json.dumps(body).encode(),
                method=method,
                headers={"Content-Type": "application/json"},
            )
            with urllib.request.urlopen(req, timeout=10) as r:
                return json.loads(r.read().decode() or "{}")

        with sync_playwright() as pw:
            browser = pw.chromium.launch(headless=True)
            page = browser.new_context(viewport={"width": 1440, "height": 900}).new_page()
            page.on(
                "console",
                lambda msg: console_errors.append(msg.text) if msg.type == "error" else None,
            )
            page.on(
                "response",
                lambda r: (expected_401_hits.append(str(r.url)) if r.url in expected_401 else bad_responses.append(f"{r.status} {r.url}"))
                if r.status >= 400
                else None,
            )

            def visit(hash_path: str) -> None:
                page.goto(f"{BASE}/#{hash_path}")
                # same-hash goto is a SAME-DOCUMENT navigation — no hashchange,
                # no re-render (the M8-01 walkthrough lesson) — always reload.
                page.reload()
                page.wait_for_timeout(1500)

            # 1 — Proxies: REAL create → table row → health → delete.
            visit("/proxies")
            assert "No proxy providers yet" in page.inner_text("body"), "proxies empty-state missing"
            page.get_by_placeholder("provider name").fill("smoke-provider")
            page.get_by_placeholder("kind: http|https|socks5 (default http)").fill("http")
            page.get_by_placeholder("http://user:pass@host:port").fill("127.0.0.1:1")
            page.get_by_role("button", name="Create", exact=True).click()
            page.wait_for_timeout(1200)
            assert "smoke-provider" in page.inner_text("body"), "created proxy provider not rendered"
            page.get_by_role("button", name="health", exact=True).click()
            page.wait_for_timeout(2500)
            health_text = page.get_by_role("button", name="health").first.inner_text()
            assert "healthy" in health_text or "unhealthy" in health_text, f"health verdict missing: {health_text!r}"
            findings.append(f"proxies: create+health OK ({health_text.split(' — ')[-1]})")
            page.get_by_role("button", name="delete", exact=True).first.click()
            page.wait_for_timeout(1200)
            assert "No proxy providers yet" in page.inner_text("body"), "proxy delete did not re-render"

            # 2 — Extensions & Stealth: honest descriptor + empty list.
            visit("/extensions")
            body = page.inner_text("body")
            assert "Stealth backend:" in body and "stock" in body, "stealth descriptor card missing"
            assert "No MV3 extensions uploaded yet" in body, "extensions empty-state missing"
            findings.append("extensions+stealth: descriptor + honest empty state OK")

            # 3 — Integrations & Webhooks: REAL catalog rows + empty ledger.
            visit("/integrations")
            body = page.inner_text("body")
            assert "Integration catalog" in body, "catalog header missing"
            assert "No webhooks registered yet" in body, "webhooks empty-state missing"
            findings.append(f"integrations: catalog rendered ({body.count('oauth')} catalog rows)")

            # 4 — Approvals & Secrets: REAL secret create/delete through the vault.
            visit("/approvals")
            assert "Deployment canary" in page.inner_text("body"), "vault canary metadata row missing"
            page.get_by_placeholder("secret name").fill("smoke-token")
            page.get_by_placeholder("kind: credential|totp|opaque (default opaque)").fill("opaque")
            page.get_by_placeholder("secret value (sealed into the vault)").fill("s3cr3t-value")
            page.get_by_role("button", name="Create", exact=True).click()
            page.wait_for_timeout(1500)
            body = page.inner_text("body")
            assert "smoke-token" in body, "secret metadata not rendered after create"
            assert "s3cr3t-value" not in body, "SECRET VALUE LEAKED INTO UI"
            findings.append("approvals+secrets: create OK, value sealed (metadata-only render)")
            page.locator("tr").filter(has_text="smoke-token").get_by_role("button", name="delete").click()
            page.wait_for_timeout(1200)
            assert "smoke-token" not in page.inner_text("body"), "secret delete did not re-render"

            # 5 — Audit & IAM: the fail-closed 401 surface, rendered honestly.
            visit("/audit")
            body = page.inner_text("body")
            assert "ALWAYS requires a valid lbap_ API token" in body, "IAM fail-closed card missing"
            assert "Audit chain verify unavailable" in body, "audit verify gate card missing"
            findings.append("audit/IAM: fail-closed 401 rendered honestly (no token in UI)")

            # 5b — Sessions (M9-03 share-capability view): honest empty
            # state. Sessions are recorded by the runtime hub (no public
            # HTTP creation route), so a share ROW requires a real browser
            # run — the M8 walkthrough covers that path; here the page's
            # empty-state honesty is the assertion.
            visit("/sessions")
            assert "No profile sessions recorded yet" in page.inner_text("body"), "sessions empty-state missing"
            findings.append("sessions: honest empty state (share rowActions need a real browser run)")

            # 6 — Teams (M9-02): seed through the REAL POST, discover through
            # the new GET list surface, render as a row.
            visit("/teams")
            assert "No teams yet" in page.inner_text("body"), "teams empty-state missing"
            created = api("POST", "/api/v4/teams", {
                "spec": {
                    "name": "acme-scout",
                    "agents": [
                        {"name": "scout", "role": "research", "provider": "lm_studio", "model": "qwen3-8b"},
                        {"name": "writer", "role": "author", "provider": "lm_studio", "model": "qwen3-32b"},
                    ],
                    "tasks": [
                        {"id": "scrape", "agent": "scout", "produces": ["raw-leads"]},
                        {"id": "draft", "agent": "writer", "depends_on": ["scrape"], "consumes": ["raw-leads"]},
                    ],
                }
            })
            team_id = created["teamId"]
            visit("/teams")
            body = page.inner_text("body")
            assert "acme-scout" in body and team_id in body, "team row not rendered from the list endpoint"
            findings.append(f"teams: seeded via real POST, discovered via GET /api/v4/teams ({team_id[:13]}…)")

            # 7 — Workspaces (M9-02): REAL create through the UI form,
            # archive through the row action, archived flag re-rendered.
            visit("/workspaces")
            assert "No workspaces yet" in page.inner_text("body"), "workspaces empty-state missing"
            page.get_by_placeholder("name (blank → unnamed staging)").fill("smoke-ws")
            page.get_by_role("button", name="Create", exact=True).click()
            page.wait_for_timeout(1200)
            body = page.inner_text("body")
            assert "smoke-ws" in body, "workspace row not rendered after create"
            page.get_by_role("button", name="archive", exact=True).first.click()
            page.wait_for_timeout(1200)
            row = page.locator("tr").filter(has_text="smoke-ws")
            assert "yes" in row.inner_text(), "archived flag did not re-render"
            findings.append("workspaces: UI create → row → archive → archived=yes re-render")

            # 8 — Workflows & Schedules (M9-05): seed a REAL workflow via
            # POST /api/v4/workflows (valid WorkflowDef: navigate step),
            # discover it through the NEW collection GET through the UI,
            # then the honest schedules empty state + the executions
            # row action reporting zero executions.
            visit("/workflows")
            assert "No workflows yet" in page.inner_text("body"), "workflows empty-state missing"
            created_wf = api("POST", "/api/v4/workflows", {
                "definition": {
                    "name": "smoke-wf",
                    "steps": [{"id": "s1", "kind": "navigate", "payload": {"url": "http://127.0.0.1:8917/healthz"}}],
                }
            })
            wf_id = created_wf["workflowId"]
            visit("/workflows")
            body = page.inner_text("body")
            assert "smoke-wf" in body and wf_id in body, "workflow row not rendered from the NEW list endpoint"
            assert "No schedules yet" in body, "schedules empty-state missing"
            page.get_by_role("button", name="executions", exact=True).first.click()
            page.wait_for_timeout(1000)
            body = page.inner_text("body")
            assert "No executions yet" in body, "executions honest empty state missing"
            findings.append(
                f"workflows: seeded via real POST, discovered via NEW GET /api/v4/workflows ({wf_id[:13]}…); schedules + executions honest empties"
            )
            browser.close()
    finally:
        server.terminate()
        try:
            server.wait(timeout=10)
        except Exception:
            server.kill()

    print("--- smoke findings ---")
    for f in findings:
        print(f"  {f}")
    generic_401_console = [
        e for e in console_errors if e.startswith("Failed to load resource") and "401" in e
    ]
    other_console = [e for e in console_errors if e not in generic_401_console]
    print(f"expected_401_hits: {sorted(set(expected_401_hits))} (need both)")
    print(f"console_errors (excluding expected-401 load notes): {other_console[:5]}")
    print(f"unexpected_4xx_5xx: {bad_responses[:5]}")
    ok = (
        not other_console
        and not bad_responses
        and len(findings) == 9
        # every generic-401 console note must pair with an expected-401
        # hit (the reload re-runs the page, so counts scale together —
        # and bad_responses being empty already proves no OTHER 4xx).
        and len(generic_401_console) <= len(expected_401_hits)
        and set(expected_401_hits) == expected_401
    )
    if not ok:
        print(
            "FAIL reasons:",
            {
                "other_console": other_console[:3],
                "bad_responses": bad_responses[:3],
                "findings": len(findings),
                "generic_401_console": len(generic_401_console),
                "expected_401_hits": sorted(expected_401_hits),
            },
        )
    print("SMOKE", "PASS" if ok else "FAIL")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
