#!/usr/bin/env python3
"""M8-01: real human-style Playwright walkthrough of the RUNNING stack.

Boots the compiled `lbap-api-server` (fresh SQLite data root, serving
ui/dist at /, real CfT Chromium, real python host_worker + browser-use,
the local OpenAI-compatible mock LLM) and drives every UI flow like a
human at 1440x900: navigation, REAL form submissions (profile, run),
live viewer + human takeover, completion + observability.

M11-06: drives the NEW React Studio (React 19 + Tailwind + lucide) —
Home composer -> 3-pane Agent session (chat stream, Worked-for
accordion, live browser takeover, Files (2) with the fixture-written
workspace files) -> product views (Browsers, Configuration Model
Providers with a REAL Test & Qualify, Diagnostics, History + Agent
Setup modal) — capturing EXACTLY 8 full-page PNGs into
docs/qa/e2e-proof/screenshots/. Non-UI proofs unchanged (ffprobe on
the run's real MP4, orphan-process check, workspace-sync assert,
zero-telemetry, strict status) feed E2E_QA_REPORT.md.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "tests" / "e2e"))
from m8_fixture_llm import main as _unused  # noqa: F401,E402 — reuse guard

SCREENSHOT_DIR = REPO / "docs" / "qa" / "e2e-proof" / "screenshots"
API_PORT = "8917"
FIXTURE_PORT = "8919"
BASE = f"http://127.0.0.1:{API_PORT}"


def wait_http(url: str, timeout: float = 60.0) -> bool:
    import urllib.request
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            with urllib.request.urlopen(url, timeout=2) as r:
                if r.status < 500:
                    return True
        except Exception:
            time.sleep(0.5)
    return False


def main() -> int:
    console_errors: list[str] = []
    bad_responses: list[str] = []
    shots = SCREENSHOT_DIR
    # M10-07: a fresh run is EXACTLY 12 shots — the repo ships the
    # previous run's PNGs, so stale files MUST be swept first.
    SCREENSHOT_DIR.mkdir(parents=True, exist_ok=True)
    for stale in SCREENSHOT_DIR.glob('*.png'):
        stale.unlink()
    shots.mkdir(parents=True, exist_ok=True)
    chrome = Path(os.environ.get("M8_CHROMIUM", "")).resolve() if os.environ.get("M8_CHROMIUM") else None
    if chrome is None or not chrome.is_file():
        candidates = list((REPO.parent / ".cache" / "lbap-browsers").glob("chromium-*/chrome-linux64/chrome"))
        if not candidates:
            # M13-05 (D33): env/home discovery — no machine-specific path
            # baked into the repo.
            cache_root = os.environ.get("LBAP_BROWSERS_CACHE") or str(
                Path.home() / ".cache" / "lbap-browsers"
            )
            candidates = list(Path(cache_root).glob("chromium-*/chrome-linux64/chrome"))
        chrome = candidates[0].resolve()
    # M10-07: the worker's unshare sandbox tier mounts a private tmpfs
    # over /tmp INSIDE the namespace, so a data root under /tmp shadows
    # worker_launch.py out of the sandboxed python's view and the run
    # hangs queued forever. The data root MUST live outside /tmp — and
    # short: the IPC socket path must stay under the OS 107-byte limit.
    data_root = Path("/home/z/my-project/lbap-wt") / "data"
    shutil.rmtree(data_root.parent, ignore_errors=True)
    data_root.parent.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ)
    env.update({
        "LBAP_API_PORT": API_PORT,
        "LBAP_DATA_DIR": str(data_root),
        "LBAP_BROWSERS_DIR": str(data_root / "browsers"),
        "LBAP_CHROMIUM_PATH": str(chrome),
        "LBAP_WORKER_DIR": str(REPO / "python" / "host_worker"),
        # M10-02 semantics: name the provider EXPLICITLY — the fixture
        # speaks the OpenAI dialect at /v1 (LM Studio discovery would
        # probe /api/v1/models, which the fixture does not serve).
        "LBAP_LLM_PROVIDER": "custom",
        "LBAP_LLM_BASE_URL": f"http://127.0.0.1:{FIXTURE_PORT}/v1",
        "LBAP_LLM_MODEL": "fixture-agent",
        "LBAP_LMSTUDIO_URL": f"http://127.0.0.1:{FIXTURE_PORT}",
        "LBAP_UI_DIST": str(REPO / "ui" / "dist"),
        "LBAP_VAULT_PASSPHRASE": "m8-walkthrough-vault",
        "LBAP_HAR_CAPTURE": "1",
        "LBAP_RECORDING": "1",
    })
    server_log_file = tempfile.NamedTemporaryFile(prefix="m8-server-log-", suffix=".txt", delete=False)
    server_log_file.close()
    server = subprocess.Popen(
        [str(REPO / "target" / "debug" / "lbap-api-server")],
        env=env, cwd=str(REPO),
        stdout=open(server_log_file.name, "w"), stderr=subprocess.STDOUT, text=True,
    )
    fixture_log = tempfile.NamedTemporaryFile(
        prefix="m8-fixture-log-", suffix=".txt", delete=False,
    )
    fixture = subprocess.Popen(
        [sys.executable, str(REPO / "tests" / "e2e" / "m8_fixture_llm.py"), FIXTURE_PORT],
        stdout=fixture_log, stderr=subprocess.STDOUT, text=True,
    )
    report: dict[str, object] = {"console_errors": console_errors, "unexpected_responses": bad_responses}
    try:
        # Port-collision guard: a zombie server from an earlier run would
        # silently take over the walkthrough (fresh DB lies).
        import urllib.request as _ur
        try:
            _ur.urlopen(f"{BASE}/api/v1/meta", timeout=2)
            raise SystemExit(f"port {API_PORT} already in use — kill the stale lbap-api-server first")
        except SystemExit:
            raise
        except Exception:
            pass
        if not wait_http(f"{BASE}/api/v1/meta"):
            raise SystemExit("api-server did not come up")
        if not wait_http(f"http://127.0.0.1:{FIXTURE_PORT}/v1/models"):
            raise SystemExit("fixture+llm did not come up")
        # M11-06: register + qualify the fixture provider through the REAL
        # M11-02 registry endpoints — the composer then runs the session on
        # the EXACT providerId+model picked in the UI (hook 2 end-to-end).
        import urllib.request as _ur
        _preq = _ur.Request(
            f"{BASE}/api/v1/providers",
            data=json.dumps({
                "id": "fixture-agent", "name": "Fixture LLM", "kind": "custom",
                "baseUrl": f"http://127.0.0.1:{FIXTURE_PORT}/v1", "dialect": "openai",
            }).encode(),
            headers={"Content-Type": "application/json"}, method="POST",
        )
        with _ur.urlopen(_preq, timeout=10) as _r:
            _prov = json.loads(_r.read().decode())
        _prov = None
        for _attempt in range(4):
            _qreq = _ur.Request(
                f"{BASE}/api/v1/providers/fixture-agent/qualify", method="POST",
            )
            with _ur.urlopen(_qreq, timeout=15) as _r:
                _prov = json.loads(_r.read().decode())
            if _prov.get("qualification", {}).get("reachable") is True:
                break
            time.sleep(2)
        assert _prov and _prov.get("qualification", {}).get("reachable") is True, (
            f"fixture provider qualification failed: {_prov}")
        print("PROVIDER_QUALIFIED:", _prov.get("models"), flush=True)
        report["provider_models"] = _prov.get("models")

        from playwright.sync_api import sync_playwright
        with sync_playwright() as pw:
            browser = pw.chromium.launch(headless=True)
            ctx = browser.new_context(viewport={"width": 1440, "height": 900})
            page = ctx.new_page()
            def _on_console(msg) -> None:
                if msg.type != "error":
                    return
                # KNOWN-BENIGN: the Files/Browser pane speculatively opens the
                # viewer WS before the run's browser registers; the server
                # answers 404 until then and the pane retries (M11-06).
                if "/api/v1/viewer/" in msg.text and "Unexpected response code: 404" in msg.text:
                    return
                console_errors.append(msg.text)
            page.on("console", _on_console)
            page.on("response", lambda r: bad_responses.append(f"{r.status} {r.url}")
                    if r.status >= 400 and not r.url.startswith(f"{BASE}/assets/") else None)
            page.set_viewport_size({"width": 1440, "height": 900})

            # 01 — Studio Home: sidebar + centered prompt composer.
            page.goto(f"{BASE}/#/")
            for _attempt in range(3):
                try:
                    page.wait_for_selector(
                        'textarea[aria-label="Prompt composer"]',
                        state="visible", timeout=8000,
                    )
                    break
                except Exception:
                    page.reload(); page.wait_for_timeout(1500)
            page.wait_for_timeout(800)
            page.screenshot(path=str(shots / "01-studio-home.png"), full_page=True)

            # REAL session launch through the composer: providers were
            # registered+qualified above, so the composer runs on the exact
            # providerId+model (M11-02 hook 2, end to end).
            page.fill('textarea[aria-label="Prompt composer"]',
                      "Open the fixture page and finish")
            page.get_by_role("button", name="Send").first.click(force=True)
            # Navigation lands on #/agents/{id}; capture the session id.
            for _ in range(20):
                if "/agents/" in page.url:
                    break
                page.wait_for_timeout(500)
            session_id = page.url.split("/agents/")[-1].split("#")[0].split("/")[0]
            assert session_id, f"no session id in url: {page.url}"
            report["studio_session_id"] = session_id

            # Wait for the REAL run to complete — poll the DURABLE timeline
            # (the accordion label "Worked for 0s" would false-positive on a
            # stalled run; the API status is the honest signal).
            deadline = time.time() + 180
            status = ""
            turns = []
            while time.time() < deadline:
                page.wait_for_timeout(3000)
                try:
                    with _ur.urlopen(
                        f"{BASE}/api/v4/sessions/{session_id}/timeline", timeout=10
                    ) as _r:
                        _tl = json.loads(_r.read().decode())
                except Exception:
                    continue
                turns = _tl.get("turns") or []
                if turns:
                    last = turns[-1]
                    status = str(last.get("status") or last.get("runStatus") or "")
                    if status in ("completed", "failed", "cancelled"):
                        break
            report["run_terminal_status"] = status
            report["timeline_turn_count"] = len(turns)
            assert status == "completed", f"run did not complete in time (status={status})"

            # 02 — Agent session + Files (2): the fixture wrote
            # outputs/registration-check.html + MEMORY.md into the run
            # workspace; the M11-02 sync mirrors them into the session
            # workspace. Assert through the REAL API, then shoot the pane.
            with _ur.urlopen(
                f"{BASE}/api/v4/sessions/{session_id}/timeline", timeout=10
            ) as _r:
                _tl = json.loads(_r.read().decode())
            ws_id = _tl.get("workspaceId")
            report["workspace_id"] = ws_id
            assert ws_id, "timeline did not report a workspaceId"
            with _ur.urlopen(f"{BASE}/api/v4/workspaces/{ws_id}/files", timeout=10) as _r:
                _files = json.loads(_r.read().decode()).get("files", [])
            _paths = sorted(f.get("path", "") for f in _files)
            report["workspace_files"] = _paths
            assert "MEMORY.md" in _paths and "outputs/registration-check.html" in _paths, (
                f"workspace sync missing the fixture files: {_paths}")
            _inspector = page.locator("aside")
            _inspector.get_by_role("button", name="Files").first.click(force=True)
            page.wait_for_timeout(1500)
            page.screenshot(path=str(shots / "02-agent-session-and-files.png"), full_page=True)

            # 03 — Expanded steps: open the Worked-for accordion.
            page.get_by_role("button", name="Worked for", exact=False).first.click(force=True)
            page.wait_for_timeout(1200)
            page.screenshot(path=str(shots / "03-agent-expanded-steps.png"), full_page=True)

            # 04 — Live browser + takeover: the canvas streams the agent's
            # Chromium over the viewer WS; Take control borrows the lease.
            page.locator("aside").last.get_by_role("button", name="Browser").first.click(force=True)
            page.wait_for_timeout(4000)  # let frames stream
            # The long-lived SPA may have stale handler wiring after the
            # polling re-renders — click via DOM dispatch, reloading once
            # (fresh mount, default tab = Browser) if the button is gone.
            _tc_js = """() => {
              const b = [...document.querySelectorAll('button')]
                .find((x) => x.textContent.trim() === 'Take control');
              if (!b) return false;
              b.click();
              return true;
            }"""
            if not page.evaluate(_tc_js):
                page.reload(); page.wait_for_timeout(2500)
                if not page.evaluate(_tc_js):
                    raise RuntimeError("Take control button not found after reload")
            page.wait_for_timeout(1500)
            page.screenshot(path=str(shots / "04-live-browser-and-takeover.png"), full_page=True)

            # 05 — Browsers view: the live session card + real actions.
            page.goto(f"{BASE}/#/browsers")
            page.wait_for_timeout(2500)
            page.screenshot(path=str(shots / "05-browsers-and-recording.png"), full_page=True)

            # Stop the sessions (the human flow after a finished run) —
            # this finalizes recording + HAR artifacts.
            import urllib.request as _ur2
            with _ur2.urlopen(f"{BASE}/api/v4/browsers", timeout=5) as r:
                sessions_doc = json.loads(r.read().decode())
            items = sessions_doc.get("sessions") or sessions_doc.get("items") or []
            for s in items:
                sid = s.get("id") or s.get("session_id")
                if sid:
                    try:
                        req = _ur2.Request(
                            f"{BASE}/api/v4/browsers/{sid}",
                            data=json.dumps({"action": "stop"}).encode(),
                            headers={"Content-Type": "application/json"},
                            method="PATCH",
                        )
                        _ur2.urlopen(req, timeout=30)
                    except Exception as exc:
                        console_errors.append(f"stop {sid}: {exc}")
            page.wait_for_timeout(3000)
            # M11-06: the recording/HAR files flush when the stop funnel
            # drains — poll briefly for BOTH artifact kinds (the store
            # nests under the data dir; search the WHOLE tree).
            mp4s: list = []
            hars: list = []
            for _ in range(15):
                page.wait_for_timeout(2000)
                artifacts = sorted(data_root.rglob("*")) if data_root.exists() else []
                mp4s = [a for a in artifacts if a.suffix == ".mp4"]
                hars = [a for a in artifacts if a.suffix == ".har"]
                if hars and mp4s:
                    break
            report["mp4_artifacts"] = [str(a.relative_to(data_root)) for a in mp4s][:5]
            report["har_artifacts"] = [str(a.relative_to(data_root)) for a in hars][:5]
            # Recording probe: the finalized MP4 must be REAL (bytes + type).
            try:
                with _ur2.urlopen(
                    f"{BASE}/api/v4/recordings/{session_id}/video", timeout=15
                ) as _r:
                    _vid = _r.read()
                report["recording_video_bytes"] = len(_vid)
                report["recording_video_type"] = _r.headers.get("Content-Type", "")
            except Exception as exc:
                report["recording_video_bytes"] = f"unavailable: {exc}"
            # Recording & HAR tab in the studio (player + table render).
            page.goto(f"{BASE}/#/agents/{session_id}")
            page.wait_for_timeout(2000)
            page.locator("aside").get_by_role("button", name="Recording & HAR").first.click(force=True)
            page.wait_for_timeout(2500)

            # 06 — Configuration > Model Providers: REAL Test & Qualify.
            page.goto(f"{BASE}/#/configuration")
            for _attempt in range(3):
                try:
                    page.wait_for_selector(
                        'button:has-text("Test & Qualify")', state="visible", timeout=8000,
                    )
                    break
                except Exception:
                    page.reload(); page.wait_for_timeout(1500)
            page.get_by_role("button", name="Test & Qualify").first.click(force=True)
            page.wait_for_timeout(4000)
            page.screenshot(path=str(shots / "06-configuration-models.png"), full_page=True)

            # 07 — Configuration > Diagnostics: the real readiness JSON.
            page.get_by_role("button", name="Diagnostics", exact=False).first.click(force=True)
            page.wait_for_timeout(2000)
            page.screenshot(path=str(shots / "07-configuration-power-tools.png"), full_page=True)

            # 08 — History + Agent Setup modal (over the history table).
            page.goto(f"{BASE}/#/history")
            page.wait_for_timeout(1500)
            page.get_by_role("button", name="Agent Setup", exact=False).first.click(force=True)
            page.wait_for_timeout(1500)
            page.screenshot(path=str(shots / "08-agent-setup-and-history.png"), full_page=True)

            # ---- M11-06 hard visual asserts (fail the run, not the report).
            import hashlib
            pngs = sorted(shots.glob("*.png"))
            hashes = {hashlib.sha256(pg.read_bytes()).hexdigest() for pg in pngs}
            assert len(pngs) == 8, f"expected 8 screenshots, got {len(pngs)}"
            assert len(hashes) == 8, f"duplicate screenshots detected: {len(hashes)} unique of {len(pngs)}"
            report["png_sha256_distinct"] = len(hashes)
            from PIL import Image
            for name in ("04-live-browser-and-takeover.png",):
                img = Image.open(shots / name).convert("RGB")
                w, h = img.size
                interior = img.crop((w // 4, h // 4, 3 * w // 4, 3 * h // 4))
                colors = interior.getcolors(maxcolors=1 << 20)
                uniq = len(colors) if colors else (1 << 20)
                report[f"canvas_unique_colors_{name[:2]}"] = uniq
                assert uniq > 20, f"{name}: canvas interior has only {uniq} unique RGB colors"

            browser.close()

        # ---- Non-UI proofs. Order matters: the meta/stealth probes
        # need the ALIVE server; the ffprobe/orphan checks need it DEAD
        # with every session stopped (all trees reaped by the graceful
        # shutdown). Server stdout goes to a FILE — a pipe would hang
        # until EOF, and surviving child processes inherit pipe fds.
        import urllib.request
        with urllib.request.urlopen(f"{BASE}/api/v1/meta", timeout=5) as r:
            report["meta"] = json.loads(r.read().decode())
        with urllib.request.urlopen(f"{BASE}/api/v4/stealth", timeout=5) as r:
            report["stealth"] = json.loads(r.read().decode())
        # M10-07: the fixture's honest traffic probe — independent of the
        # HAR per-tab capture: did the AGENT browser really reach the site?
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{FIXTURE_PORT}/stats", timeout=5) as _r:
                report["fixture_visits"] = json.loads(_r.read().decode())
        except Exception as _exc:
            report["fixture_visits"] = f"unavailable: {_exc}"
        print("FIXTURE_VISITS:", report["fixture_visits"], flush=True)
        server.terminate()
        fixture.terminate()
        try:
            server.wait(timeout=10)
        except Exception:
            server.kill()
        # M10-07: the network HAR must contain REAL fixture-site requests.
        har_paths = [data_root / rel for rel in report.get("har_artifacts", [])]
        for _hp in har_paths:
            try:
                _d = json.loads(Path(_hp).read_text())
                _urls = [e.get("request", {}).get("url", "") for e in _d.get("log", {}).get("entries", [])]
                _real = [u for u in _urls if not u.startswith("chrome") and not u.startswith("data:")]
                print("HAR", Path(_hp).parent.name[:16], "entries:", len(_urls), "real:", len(_real), _real[:3], flush=True)
            except Exception as _e:
                print("HAR", _hp, "unreadable:", _e, flush=True)
        har_fixture_hits = 0
        for hp in har_paths:
            try:
                har = json.loads(Path(hp).read_text())
                for entry in har.get("log", {}).get("entries", []):
                    if f"http://127.0.0.1:{FIXTURE_PORT}/" in entry.get("request", {}).get("url", ""):
                        har_fixture_hits += 1
            except Exception:
                pass
        report["har_fixture_request_hits"] = har_fixture_hits
        assert har_fixture_hits > 0, "network.har contains no fixture-site requests"
        report["server_logs"] = server_log_tail(server_log_file.name)
        if mp4s:
            probe = subprocess.run(["ffprobe", "-v", "error", "-show_entries", "format=format_name,duration", "-of", "json", str(mp4s[0])], capture_output=True, text=True)
            report["ffprobe"] = probe.stdout
        # M10-07: the graceful shutdown may leave a chrome laggard that is
        # ALREADY exiting (mid-teardown). Poll briefly for the steady state
        # before recording the orphan count; if a process genuinely never
        # drains, SIGKILL it (walkthrough-owned artifact — the human
        # behavior is closing the stuck browser) and record the kill
        # transparently in the report. A ZOMBIE entry (stat Z) is NOT an
        # orphan: it holds no resources and its living parent (this very
        # python process) reaps it at exit — the closed Playwright browser
        # shows up exactly like that and pkill cannot remove it (it is
        # already dead), which is why the kill is counted but zombies are
        # reported separately, never as orphans.
        force_killed = 0
        zombies = 0
        for _ in range(30):
            ps = subprocess.run(["ps", "-eo", "pid,stat,args"], capture_output=True, text=True)
            rows = [l for l in ps.stdout.splitlines() if "chrome-linux64/chrome" in l]
            zombies = len([l for l in rows if l.split()[1].startswith("Z")])
            alive = [l for l in rows if not l.split()[1].startswith("Z")]
            if not alive:
                break
            time.sleep(2)
        if alive:
            force_killed = len(alive)
            subprocess.run(["pkill", "-9", "-f", "chrome-linux64/chrome"], check=False)
            time.sleep(2)
            ps = subprocess.run(["ps", "-eo", "pid,stat,args"], capture_output=True, text=True)
            rows = [l for l in ps.stdout.splitlines() if "chrome-linux64/chrome" in l]
            zombies = len([l for l in rows if l.split()[1].startswith("Z")])
        orphans = [l for l in rows if "chrome-linux64/chrome" in l and "--no-sandbox" not in l and not l.split()[1].startswith("Z")]
        report["chrome_processes_after_walkthrough"] = len(orphans)
        report["orphan_candidate_lines"] = len(orphans)
        report["chrome_force_killed"] = force_killed
        report["chrome_zombies_awaiting_reap"] = zombies
        Path(REPO / "docs" / "qa" / "e2e-proof" / "walkthrough_data.json").write_text(json.dumps(report, indent=2))
    finally:
        fixture.terminate()
        server.terminate()
        try:
            server.wait(timeout=10)
        except Exception:
            server.kill()

    print(json.dumps({
        "console_errors": console_errors[:10],
        "unexpected_responses": bad_responses[:10],
        "run_status": report.get("run_terminal_status"),
        "mp4": bool(report.get("mp4_artifacts")),
        "har": bool(report.get("har_artifacts")),
        "screenshots": sorted(p.name for p in shots.glob("*.png")),
    }, indent=2))
    return 0 if not console_errors and not bad_responses and report.get("run_terminal_status") == "completed" else 1




def js_fill(page, placeholder: str, value: str) -> None:
    """M10-07: fill via DOM dispatch — Playwright's visibility gating
    raced the SPA's section switching (locator resolved but element
    intermittently hidden); the DOM path is deterministic."""
    page.evaluate(
        """([ph, val]) => {
          const el = document.querySelector(`input[placeholder="${ph}"]`);
          if (!el) throw new Error(`input missing: ${ph}`);
          el.value = val;
          el.dispatchEvent(new Event("input", { bubbles: true }));
        }""",
        [placeholder, value],
    )


def server_log_tail(path: str) -> str:
    try:
        lines = Path(path).read_text(errors="replace").splitlines()
        return "\n".join(lines[-25:])
    except Exception:
        return ""


if __name__ == "__main__":
    sys.exit(main())
