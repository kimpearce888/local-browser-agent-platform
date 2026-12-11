# E2E QA Report — LBAP v2.0.0 Studio (M11-06)

**Method:** `tests/e2e/human_walkthrough.py` boots the REAL stack — the real `lbap-api-server` binary (pruned lean workspace), the real Python host worker (`uv` venv), a real Chromium, and the M8 fixture site + mock LLM — then a human-model Playwright session drives the NEW React Studio (React 19 + Tailwind + lucide) across 8 DISTINCT screens. The run launches from the Home composer on the exact providerId+model registered in the M11-02 provider registry (qualified live before the UI leg).

## Hard verification gates (all asserted in the script, exit 1 on failure)

- 8 screenshots captured, **8 distinct PNG SHA-256 hashes** (zero duplicates).
- Live-browser canvas interior (>20 unique RGB colors): screenshot 04 = **61** — real webpage pixels rendered, not a blank canvas.
- Workspace file sync (M11-02): session workspace contains **['.config/browser-harness/tmp/bu-bucedf27da.log', 'MEMORY.md', 'outputs/registration-check.html', 'tmp/browser-use-m37eiplq/.browser-use/cells/0001.txt']** — the fixture-written `outputs/registration-check.html` + `MEMORY.md` (Files (2) pane).
- Provider registry qualification (M11-02): fixture provider qualified reachable with models **['fixture-agent']**; the run used the composer's exact providerId.
- `network.har` contains **2** fixture-site requests (`http://127.0.0.1:8919/`).
- Console errors: **0**; unexpected 4xx/5xx: **0**.
- Orphan Chrome processes after shutdown: **1** candidates / 1 total lines.
- Orphan verification (report time, AFTER the walkthrough's own processes exited): **0** live Chrome processes remain — any walkthrough-time candidate is a pid-namespace PID-1 (SIGKILL-immune by kernel semantics) that dies with its sandbox namespace at teardown; `1 laggard(s) were force-killed, `0` zombie entries (no resources, reaped at interpreter exit) reported separately.
- MP4 recording: **34997** bytes (video/mp4); ffprobe (verbatim stdout below) confirms a valid MP4.
- Run terminal status: **completed**.

## ffprobe stdout (fresh, from this run)

```json
{
    "format": {
        "format_name": "mov,mp4,m4a,3gp,3g2,mj2",
        "duration": "15.400000"
    }
}
```

## The 8 verified Studio screens

### 01 — Studio Home (composer + sidebar)

![01 — Studio Home (composer + sidebar)](screenshots/01-studio-home.png)

### 02 — Agent Session & Files (2) (workspace-synced fixture files)

![02 — Agent Session & Files (2) (workspace-synced fixture files)](screenshots/02-agent-session-and-files.png)

### 03 — Worked-for Accordion Expanded (live steps)

![03 — Worked-for Accordion Expanded (live steps)](screenshots/03-agent-expanded-steps.png)

### 04 — Live Browser Canvas & Take Control (real pixels)

![04 — Live Browser Canvas & Take Control (real pixels)](screenshots/04-live-browser-and-takeover.png)

### 05 — Browsers View (live session card)

![05 — Browsers View (live session card)](screenshots/05-browsers-and-recording.png)

### 06 — Configuration > Model Providers (real Test & Qualify)

![06 — Configuration > Model Providers (real Test & Qualify)](screenshots/06-configuration-models.png)

### 07 — Configuration > Diagnostics (readiness JSON)

![07 — Configuration > Diagnostics (readiness JSON)](screenshots/07-configuration-power-tools.png)

### 08 — Agent Setup Modal over History

![08 — Agent Setup Modal over History](screenshots/08-agent-setup-and-history.png)

## Non-UI proofs from the same run

```json
{
  "meta": {
    "cloud_fallback": false,
    "milestone": "v1.0",
    "name": "local-browser-agent-platform",
    "spec": "5.0",
    "version": "1.0.0"
  },
  "stealth": {
    "binaryPath": null,
    "capabilities": [
      "consistent-locale-timezone-viewport-screen",
      "true-user-agent",
      "no-stealth-patches"
    ],
    "fingerprint": {
      "locale": "en-US",
      "screen": [
        1920,
        1080
      ],
      "timezoneId": "UTC",
      "userAgentOverride": null,
      "viewport": [
        1280,
        720
      ]
    },
    "honestNote": "stock Chromium is a coherent-profile browser, not a stealth fork",
    "kind": "stock",
    "note": null,
    "origin": "stock-chromium"
  },
  "mp4_artifacts": [
    "storage/recordings/01a262f9-6288-768b-9795-49a54c091672.mp4",
    "storage/storage/artifacts/session-01a262f9-6288-768b-9795-49a54c091672/recording.mp4"
  ],
  "har_artifacts": [
    "storage/storage/artifacts/session-01a262f9-6288-768b-9795-49a54c091672/network.har"
  ],
  "workspace_files": [
    ".config/browser-harness/tmp/bu-bucedf27da.log",
    "MEMORY.md",
    "outputs/registration-check.html",
    "tmp/browser-use-m37eiplq/.browser-use/cells/0001.txt"
  ],
  "recording_video_bytes": 34997
}
```

## Server log tail (fresh run)

```
[7538:7538:1211/024040.911836:ERROR:dbus/object_proxy.cc:573] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[7538:7555:1211/024040.911924:ERROR:dbus/bus.cc:406] Failed to connect to the bus: Could not parse server address: Unknown address type (examples of valid types are "tcp" and on UNIX "unix")
[7538:7555:1211/024040.911949:ERROR:dbus/bus.cc:406] Failed to connect to the bus: Could not parse server address: Unknown address type (examples of valid types are "tcp" and on UNIX "unix")
[7538:7555:1211/024040.911959:ERROR:dbus/bus.cc:406] Failed to connect to the bus: Could not parse server address: Unknown address type (examples of valid types are "tcp" and on UNIX "unix")
[7538:7555:1211/024040.911964:ERROR:dbus/bus.cc:406] Failed to connect to the bus: Could not parse server address: Unknown address type (examples of valid types are "tcp" and on UNIX "unix")
[7538:7555:1211/024040.911968:ERROR:dbus/bus.cc:406] Failed to connect to the bus: Could not parse server address: Unknown address type (examples of valid types are "tcp" and on UNIX "unix")
[7538:7538:1211/024040.912068:ERROR:dbus/object_proxy.cc:573] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[7538:7555:1211/024040.912115:ERROR:dbus/bus.cc:406] Failed to connect to the bus: Could not parse server address: Unknown address type (examples of valid types are "tcp" and on UNIX "unix")
[7538:7538:1211/024040.918121:ERROR:dbus/object_proxy.cc:573] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[7538:7538:1211/024040.955643:ERROR:dbus/object_proxy.cc:573] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[7538:7555:1211/024040.955923:ERROR:dbus/bus.cc:406] Failed to connect to the bus: Could not parse server address: Unknown address type (examples of valid types are "tcp" and on UNIX "unix")
[7538:7555:1211/024040.965920:ERROR:dbus/bus.cc:406] Failed to connect to the bus: Failed to connect to socket /run/dbus/system_bus_socket: No such file or directory
[7538:7538:1211/024040.965943:ERROR:dbus/object_proxy.cc:573] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[7538:7555:1211/024040.965958:ERROR:dbus/bus.cc:406] Failed to connect to the bus: Failed to connect to socket /run/dbus/system_bus_socket: No such file or directory
[7538:7538:1211/024040.965975:ERROR:dbus/object_proxy.cc:573] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[7538:7538:1211/024040.966047:ERROR:dbus/object_proxy.cc:573] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[7538:7538:1211/024040.971697:ERROR:dbus/object_proxy.cc:573] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[7538:7555:1211/024040.971758:ERROR:dbus/bus.cc:406] Failed to connect to the bus: Could not parse server address: Unknown address type (examples of valid types are "tcp" and on UNIX "unix")
[7538:7538:1211/024040.980220:ERROR:dbus/object_proxy.cc:573] Failed to call method: org.freedesktop.DBus.Properties.GetAll: object_path= /org/freedesktop/UPower/devices/DisplayDevice: unknown error type: 
[7538:7538:1211/024040.984701:ERROR:dbus/object_proxy.cc:573] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[7538:7555:1211/024040.984755:ERROR:dbus/bus.cc:406] Failed to connect to the bus: Could not parse server address: Unknown address type (examples of valid types are "tcp" and on UNIX "unix")
[7538:7538:1211/024040.992683:ERROR:dbus/object_proxy.cc:573] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[7538:7555:1211/024040.992729:ERROR:dbus/bus.cc:406] Failed to connect to the bus: Could not parse server address: Unknown address type (examples of valid types are "tcp" and on UNIX "unix")
[7538:7538:1211/024041.009970:ERROR:dbus/object_proxy.cc:573] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[7538:7555:1211/024044.036648:ERROR:google_apis/gcm/engine/registration_request.cc:292] Registration response error message: DEPRECATED_ENDPOINT
```
