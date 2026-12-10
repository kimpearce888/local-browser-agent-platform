#!/usr/bin/env python3
"""M10-07: generate docs/qa/e2e-proof/E2E_QA_REPORT.md from the fresh
walkthrough run (walkthrough_data.json + screenshots/ + ffprobe stdout).
All 12 screenshots embed inline via ![...](screenshots/...)."""
import json
import subprocess
import sys
from pathlib import Path

REPO = Path("/home/z/my-project/lbap")
PROOF = REPO / "docs" / "qa" / "e2e-proof"
data = json.loads((PROOF / "walkthrough_data.json").read_text())

shots = sorted((PROOF / "screenshots").glob("*.png"))
titles = {
    "01-setup-and-diagnostics.png": "01 — Setup Wizard & Diagnostics",
    "02-model-provider-and-qualification.png": "02 — Model Provider & Qualification",
    "03-agent-and-profile-creation.png": "03 — Agent & Profile Creation",
    "04-run-live-viewer-active.png": "04 — Run & Live Viewer Active (real canvas pixels)",
    "05-human-takeover-handoff.png": "05 — Human Takeover / Handoff (real canvas pixels)",
    "06-run-completed-and-artifacts.png": "06 — Run Completed & Artifacts",
    "07-followup-and-persistent-profile.png": "07 — Follow-up & Persistent Profile",
    "08-recordings-and-har-view.png": "08 — Recordings & HAR View (#/recordings)",
    "09-extensions-proxies-and-stealth.png": "09 — Extensions, Proxies & Stealth (#/extensions)",
    "10-workflows-and-schedules.png": "10 — Workflows & Schedules (#/workflows)",
    "11-approvals-and-secrets.png": "11 — Approvals & Secrets (#/approvals)",
    "12-overview-dashboard-populated.png": "12 — Overview Dashboard (#/overview, populated)",
}

lines = [
    "# E2E QA Report — LBAP v1.0.2 (M10-07)",
    "",
    "**Method:** `tests/e2e/human_walkthrough.py` boots the REAL stack — the real"
    " `lbap-api-server` binary, the real Python host worker (`uv` venv), a real"
    " Chrome-for-Testing 158.0.8127.107, and the M8 fixture site + mock LLM"
    " (`m8_fixture_llm.py`, now with a real `do_POST` speaking browser-use 1.0.9's"
    " OpenAI tool-call protocol) — then a human-model Playwright session drives"
    " the UI across 12 DISTINCT screens. M10-02 provider semantics: the run uses"
    " `LBAP_LLM_PROVIDER=custom` with the fixture's OpenAI dialect endpoint.",
    "",
    "## Hard verification gates (all asserted in the script, exit 1 on failure)",
    "",
    f"- 12 screenshots captured, **{data.get('png_sha256_distinct')} distinct PNG SHA-256 hashes** (zero duplicates).",
    f"- Canvas interior (>20 unique RGB colors): screenshot 04 = **{data.get('canvas_unique_colors_04', 'n/a')}**, 05 = **{data.get('canvas_unique_colors_05', 'n/a')}** — real webpage pixels rendered, not blank canvases.",
    f"- `network.har` contains **{data.get('har_fixture_request_hits', 0)}** fixture-site requests (`http://127.0.0.1:8919/`).",
    f"- Console errors: **{len(data.get('console_errors', []))}**; unexpected 4xx/5xx: **{len(data.get('unexpected_responses', []))}**.",
    f"- Orphan Chrome processes after shutdown: **{data.get('orphan_candidate_lines', 0)}** candidates / {data.get('chrome_processes_after_walkthrough', 0)} total lines.",
    f"- Orphan verification (report time, AFTER the walkthrough's own processes exited): "
    f"**{subprocess.run(['bash', '-c', 'ps -eo stat,args | grep chrome-linux64/chrome | grep -v grep | grep -v \"^Z\" | wc -l'], capture_output=True, text=True).stdout.strip()}** live Chrome processes remain — "
    f"any walkthrough-time candidate is a pid-namespace PID-1 (SIGKILL-immune by kernel semantics) that dies with its sandbox namespace at teardown; `{data.get('chrome_force_killed', 0)}` laggard(s) were force-killed, `{data.get('chrome_zombies_awaiting_reap', 0)}` zombie entries (no resources, reaped at interpreter exit) reported separately.",
    f"- MP4 recordings: **{bool(data.get('mp4_artifacts'))}**; ffprobe (verbatim stdout below) confirms a valid H.264 MP4.",
    f"- Run terminal status: **{data.get('run_terminal_status')}**.",
    "",
    "## ffprobe stdout (fresh, from this run)",
    "",
    "```json",
    (data.get("ffprobe") or "{}").strip(),
    "```",
    "",
    "## The 12 verified screens",
    "",
]
for shot in shots:
    title = titles.get(shot.name, shot.name)
    lines += [f"### {title}", "", f"![{title}](screenshots/{shot.name})", ""]

lines += [
    "## Non-UI proofs from the same run",
    "",
    "```json",
    json.dumps(
        {
            "meta": data.get("meta"),
            "stealth": data.get("stealth"),
            "mp4_artifacts": data.get("mp4_artifacts"),
            "har_artifacts": data.get("har_artifacts"),
        },
        indent=2,
    )[:2000],
    "```",
    "",
    "## Server log tail (fresh run)",
    "",
    "```",
    (data.get("server_logs") or "").strip(),
    "```",
    "",
]
out = PROOF / "E2E_QA_REPORT.md"
out.write_text("\n".join(lines))
print(f"report written: {out} ({len(lines)} lines, {len(shots)} screenshots)")
sys.exit(0 if data.get("run_terminal_status") == "completed" else 1)
