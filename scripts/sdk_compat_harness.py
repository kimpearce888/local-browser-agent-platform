#!/usr/bin/env python3
"""Live browser-use-sdk (3.12.x) compatibility harness against the local
LBAP /api/v4 facade (M2-03, ADR-024).

Spawns the real api-server binary on a loopback port with an isolated data
root, points the REAL SDK at it via `base_url`, drives every SDK v4 method
that exists in 3.12.1, and records PASS / EXPECTED-FAIL / FAIL per call.

Known local gaps (declared, not silent): integration authorize without
provider configuration -> 400 (listing the missing env vars), disconnect
with nothing connected -> 404. (M13-05 D28: the old share/proxy 501
declarations are gone — both surfaces are REAL since M2-06/M2-07.)

Output: JSON matrix on stdout + exit code 0 when every result is PASS or
EXPECTED-FAIL (i.e. no surprise incompatibilities).
"""

from __future__ import annotations

import json
import os
import socket
import subprocess
import sys
import tempfile
import time
import uuid
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
SERVER_BIN = REPO / "target/debug/lbap-api-server"
RESULTS: list[dict] = []


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def record(method: str, ok: bool, detail: str, expected: bool = False) -> None:
    RESULTS.append(
        {"method": method, "result": "EXPECTED-FAIL" if expected else ("PASS" if ok else "FAIL"), "detail": detail}
    )
    print(f"  [{'PASS' if ok else ('EXPECTED-FAIL' if expected else 'FAIL')}] {method}: {detail}")


def check(label: str, fn, expect_status: tuple[int, ...] = ()) -> None:
    """Run one SDK call; a BrowserUseError whose status is in expect_status
    counts as EXPECTED-FAIL (a declared local gap)."""
    try:
        value = fn()
        record(label, True, f"returned {type(value).__name__}")
        return value
    except Exception as exc:  # noqa: BLE001 — the harness records, never crashes
        status = getattr(exc, "status_code", None)
        if status is not None and status in expect_status:
            record(label, False, f"HTTP {status} (declared gap)", expected=True)
        else:
            record(label, False, f"{type(exc).__name__}: {exc}"[:220])
        return None


def main() -> int:
    import browser_use_sdk  # noqa: F401 — presence is the harness precondition
    from browser_use_sdk.v4.client import BrowserUse

    # 1. Build + spawn the real server.
    if not SERVER_BIN.exists():
        subprocess.run(
            ["cargo", "build", "-p", "api-server", "--bin", "lbap-api-server"],
            cwd=REPO, check=True, capture_output=True,
        )
    port = free_port()
    data_root = Path(tempfile.mkdtemp(prefix="lbap-sdk-harness-"))
    env = dict(os.environ, LBAP_API_PORT=str(port), LBAP_DATA_DIR=str(data_root))
    server = subprocess.Popen(
        [str(SERVER_BIN)], cwd=REPO, env=env,
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        import httpx
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            try:
                if httpx.get(f"http://127.0.0.1:{port}/healthz", timeout=1).status_code == 200:
                    break
            except httpx.TransportError:
                time.sleep(0.2)
        else:
            raise RuntimeError("server did not become healthy in 30s")

        client = BrowserUse(api_key="local-harness", base_url=f"http://127.0.0.1:{port}/api/v4", timeout=10.0)

        print("== workspaces")
        ws = check("workspaces.create", lambda: client.workspaces.create(name="sdk-ws"))
        ws_id = ws.id if ws else str(uuid.uuid4())
        check("workspaces.get", lambda: client.workspaces.get(ws_id))
        check("workspaces.update", lambda: client.workspaces.update(ws_id, name="sdk-ws-2"))
        src = Path(data_root) / "upload-src.csv"
        src.write_text("a,b\n1,2\n")
        uploaded = check("workspaces.upload (presign+PUT)", lambda: client.workspaces.upload(ws_id, src))
        check("workspaces.files", lambda: client.workspaces.files(ws_id))
        check("workspaces.size", lambda: client.workspaces.size(ws_id))
        if uploaded:
            check("workspaces.delete_file", lambda: client.workspaces.delete_file(ws_id, path="upload-src.csv"))
        check("workspaces.delete", lambda: client.workspaces.delete(ws_id))

        print("== runs")
        ws2 = client.workspaces.create(name="run-ws")
        run = check("runs.create", lambda: client.runs.create("collect headlines", model="bu-4.0-mini", workspace_id=ws2.id))
        run_id = run.id if run else str(uuid.uuid4())
        got_run = check("runs.get", lambda: client.runs.get(run_id))
        if got_run is not None:
            # ADR-025: totals are real ints, honestly zero before a worker
            # reports usage (the harness runs without an LLM backend).
            record(
                "usage totals present (honest zeros pre-worker)",
                isinstance(got_run.total_input_tokens, int) and got_run.total_input_tokens == 0,
                f"input={got_run.total_input_tokens} output={got_run.total_output_tokens} cost={got_run.total_cost_usd}",
            )
        check("runs.status", lambda: client.runs.status(run_id))
        check("runs.list", lambda: client.runs.list(session_id=run.session_id, limit=10))
        check("runs.events", lambda: client.runs.events(run_id))
        check("runs.attachments", lambda: client.runs.attachments(run_id))
        check("runs.cancel", lambda: client.runs.cancel(run_id))
        ev = check("runs.wait_for_event(run.cancelled)", lambda: client.runs.wait_for_event(run_id, "run.cancelled", timeout=10, interval=0.3))
        if ev is not None:
            record("runs.wait_for_event sees terminal type", ev.type == "run.cancelled", f"event type={ev.type}")

        print("== sessions")
        check("sessions.list", lambda: client.sessions.list())
        check("sessions.get", lambda: client.sessions.get(run.session_id))
        check("sessions.update", lambda: client.sessions.update(run.session_id, title="sdk-title"))
        check("sessions.cost", lambda: client.sessions.cost(run.session_id))
        check("sessions.update_cost_cap", lambda: client.sessions.update_cost_cap(run.session_id, max_cost_usd=3.5))
        check("sessions.get_share (None expected)", lambda: client.sessions.get_share(run.session_id))
        check("sessions.send_message", lambda: client.sessions.send_message(run.session_id, "hello", interrupt=True))
        msgs = client.sessions.list_messages(run.session_id) if hasattr(client.sessions, "list_messages") else None
        if msgs is not None:
            mid = msgs.messages[0].id if getattr(msgs, "messages", None) else None
            if mid is not None:
                check("sessions.get_message", lambda: client.sessions.get_message(run.session_id, mid))
                check("sessions.remove_message", lambda: client.sessions.remove_message(run.session_id, mid))
        share = check("sessions.create_share (M2-07)", lambda: client.sessions.create_share(run.session_id))
        if share is not None:
            record("sessions.create_share schema", bool(share.share_token) and share.share_url.endswith(f"/api/v4/share/{share.share_token}") and share.is_active, f"token={share.share_token[:8]}… url={share.share_url}")
            record("sessions.create_share reuses the token", client.sessions.create_share(run.session_id).share_token == share.share_token, "POST is a durable upsert (SDK contract)")
        check("sessions.update_share (M2-07 revoke)", lambda: client.sessions.update_share(run.session_id, is_active=False))
        if share is not None:
            after = client.sessions.get_share(run.session_id)
            record("sessions.share revoked state", after is not None and after.share_token == share.share_token and not after.is_active, f"isActive={after.is_active if after else None}")
            client.sessions.update_share(run.session_id, is_active=True)
            re_on = client.sessions.get_share(run.session_id)
            record("sessions.share re-enabled", re_on is not None and re_on.is_active, f"isActive={re_on.is_active if re_on else None}")
        check("sessions.purge", lambda: client.sessions.purge(run.session_id))

        print("== browsers")
        br = check("browsers.create (allowResizing/pdfRendererEnabled)", lambda: client.browsers.create(allow_resizing=True, pdf_renderer_enabled=True))
        br_id = br.id if br else str(uuid.uuid4())
        check("browsers.list", lambda: client.browsers.list())
        check("browsers.get", lambda: client.browsers.get(br_id))
        check("browsers.downloads", lambda: client.browsers.downloads(br_id))
        check("browsers.stop", lambda: client.browsers.stop(br_id))

        print("== profiles")
        prof = check("profiles.create", lambda: client.profiles.create(name="sdk-profile"))
        prof_id = prof.id if prof else str(uuid.uuid4())
        check("profiles.list", lambda: client.profiles.list())
        check("profiles.get", lambda: client.profiles.get(prof_id))
        check("profiles.update", lambda: client.profiles.update(prof_id, name="sdk-renamed"))
        check("profiles.delete", lambda: client.profiles.delete(prof_id))

        print("== extensions")
        ext_zip = Path(data_root) / "ext.zip"
        import zipfile
        with zipfile.ZipFile(ext_zip, "w") as zf:
            zf.writestr("manifest.json", json.dumps({"manifest_version": 3, "name": "sdk-ext", "version": "1.0.0", "permissions": ["storage"]}))
        ext = check("extensions.create (zip upload)", lambda: client.extensions.create(ext_zip))
        ext_id = ext.id if ext else str(uuid.uuid4())
        check("extensions.list", lambda: client.extensions.list())
        check("extensions.get", lambda: client.extensions.get(ext_id))
        check("extensions.delete", lambda: client.extensions.delete(ext_id))

        print("== integrations + wallet")
        check("integrations.list", lambda: client.integrations.list())
        check("integrations.categories", lambda: client.integrations.categories())
        check("integrations.status(github)", lambda: client.integrations.status("github"))
        # M7-06 (ADR-061): OAuth is REAL — an unconfigured provider is a
        # 400 naming the exact missing env vars; never a 501.
        check(
            "integrations.authorize (400 unconfigured provider, M7-06)",
            lambda: client.integrations.authorize("github"),
            expect_status=(400,),
        )
        check(
            "integrations.disconnect (404 nothing connected, M7-06)",
            lambda: client.integrations.disconnect("github"),
            expect_status=(404,),
        )

        client.close()
    finally:
        server.terminate()
        server.wait(timeout=10)

    summary: dict[str, int] = {}
    for r in RESULTS:
        summary[r["result"]] = summary.get(r["result"], 0) + 1
    print("\n== SUMMARY:", json.dumps(summary))
    print(json.dumps(RESULTS, indent=2))
    out = REPO / "docs/compat/sdk-matrix-latest.json"
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps({"summary": summary, "results": RESULTS}, indent=2) + "\n")
    return 0 if summary.get("FAIL", 0) == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
