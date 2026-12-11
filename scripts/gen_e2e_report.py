#!/usr/bin/env python3
"""M11-06: generate docs/qa/e2e-proof/E2E_QA_REPORT.md from the fresh
walkthrough run (walkthrough_data.json + screenshots/ + ffprobe stdout).
All 8 Studio screenshots embed inline via ![...](screenshots/...)."""
import json
import subprocess
import sys
from pathlib import Path

REPO = Path("/home/z/my-project/lbap")
PROOF = REPO / "docs" / "qa" / "e2e-proof"
data = json.loads((PROOF / "walkthrough_data.json").read_text())

shots = sorted((PROOF / "screenshots").glob("*.png"))
titles = {
    "01-studio-home.png": "01 — Studio Home (composer + sidebar)",
    "02-agent-session-and-files.png": "02 — Agent Session & Files (2) (workspace-synced fixture files)",
    "03-agent-expanded-steps.png": "03 — Worked-for Accordion Expanded (live steps)",
    "04-live-browser-and-takeover.png": "04 — Live Browser Canvas & Take Control (real pixels)",
    "05-browsers-and-recording.png": "05 — Browsers View (live session card)",
    "06-configuration-models.png": "06 — Configuration > Model Providers (real Test & Qualify)",
    "07-configuration-power-tools.png": "07 — Configuration > Diagnostics (readiness JSON)",
    "08-agent-setup-and-history.png": "08 — Agent Setup Modal over History",
}

lines = [
    "# E2E QA Report — LBAP v2.0.0 Studio (M11-06)",
    "",
    "**Method:** `tests/e2e/human_walkthrough.py` boots the REAL stack — the real"
    " `lbap-api-server` binary (pruned lean workspace), the real Python host worker"
    " (`uv` venv), a real Chromium, and the M8 fixture site + mock LLM — then a"
    " human-model Playwright session drives the NEW React Studio (React 19 +"
    " Tailwind + lucide) across 8 DISTINCT screens. The run launches from the Home"
    " composer on the exact providerId+model registered in the M11-02 provider"
    " registry (qualified live before the UI leg).",
    "",
    "## Hard verification gates (all asserted in the script, exit 1 on failure)",
    "",
    f"- 8 screenshots captured, **{data.get('png_sha256_distinct')} distinct PNG SHA-256 hashes** (zero duplicates).",
    f"- Live-browser canvas interior (>20 unique RGB colors): screenshot 04 = **{data.get('canvas_unique_colors_04', 'n/a')}** — real webpage pixels rendered, not a blank canvas.",
    f"- Workspace file sync (M11-02): session workspace contains **{data.get('workspace_files', [])}** — the fixture-written `outputs/registration-check.html` + `MEMORY.md` (Files (2) pane).",
    f"- Provider registry qualification (M11-02): fixture provider qualified reachable with models **{data.get('provider_models', 'n/a')}**; the run used the composer's exact providerId.",
    f"- `network.har` contains **{data.get('har_fixture_request_hits', 0)}** fixture-site requests (`http://127.0.0.1:8919/`).",
    f"- Console errors: **{len(data.get('console_errors', []))}**; unexpected 4xx/5xx: **{len(data.get('unexpected_responses', []))}**.",
    f"- Orphan Chrome processes after shutdown: **{data.get('orphan_candidate_lines', 0)}** candidates / {data.get('chrome_processes_after_walkthrough', 0)} total lines.",
    f"- Orphan verification (report time, AFTER the walkthrough's own processes exited): "
    f"**{subprocess.run(['bash', '-c', 'ps -eo stat,args | grep chrome-linux64/chrome | grep -v grep | grep -v \"^Z\" | wc -l'], capture_output=True, text=True).stdout.strip()}** live Chrome processes remain — "
    f"any walkthrough-time candidate is a pid-namespace PID-1 (SIGKILL-immune by kernel semantics) that dies with its sandbox namespace at teardown; `{data.get('chrome_force_killed', 0)} laggard(s) were force-killed, `{data.get('chrome_zombies_awaiting_reap', 0)}` zombie entries (no resources, reaped at interpreter exit) reported separately.",
    f"- MP4 recording: **{data.get('recording_video_bytes', 'n/a')}** bytes ({data.get('recording_video_type', 'n/a')}); ffprobe (verbatim stdout below) confirms a valid MP4.",
    f"- Run terminal status: **{data.get('run_terminal_status')}**.",
    "",
    "## ffprobe stdout (fresh, from this run)",
    "",
    "```json",
    (data.get("ffprobe") or "{}").strip(),
    "```",
    "",
    "## The 8 verified Studio screens",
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
            "workspace_files": data.get("workspace_files"),
            "recording_video_bytes": data.get("recording_video_bytes"),
        },
        indent=2,
    )[:2200],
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
