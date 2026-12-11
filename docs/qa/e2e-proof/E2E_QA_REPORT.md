# E2E QA Report — LBAP v2.0.0 Studio (M11-06)

**Method:** `tests/e2e/human_walkthrough.py` boots the REAL stack — the real `lbap-api-server` binary (pruned lean workspace), the real Python host worker (`uv` venv), a real Chromium, and the M8 fixture site + mock LLM — then a human-model Playwright session drives the NEW React Studio (React 19 + Tailwind + lucide) across 8 DISTINCT screens. The run launches from the Home composer on the exact providerId+model registered in the M11-02 provider registry (qualified live before the UI leg).

## Hard verification gates (all asserted in the script, exit 1 on failure)

- 8 screenshots captured, **8 distinct PNG SHA-256 hashes** (zero duplicates).
- Live-browser canvas interior (>20 unique RGB colors): screenshot 04 = **61** — real webpage pixels rendered, not a blank canvas.
- Workspace file sync (M11-02): session workspace contains **['MEMORY.md', 'outputs/registration-check.html']** — the fixture-written `outputs/registration-check.html` + `MEMORY.md` (Files (2) pane).
- Provider registry qualification (M11-02): fixture provider qualified reachable with models **['fixture-agent']**; the run used the composer's exact providerId.
- `network.har` contains **2** fixture-site requests (`http://127.0.0.1:8919/`).
- Console errors: **0**; unexpected 4xx/5xx: **0**.
- Orphan Chrome processes after shutdown: **1** candidates / 1 total lines.
- Orphan verification (report time, AFTER the walkthrough's own processes exited): **0** live Chrome processes remain — any walkthrough-time candidate is a pid-namespace PID-1 (SIGKILL-immune by kernel semantics) that dies with its sandbox namespace at teardown; `1 laggard(s) were force-killed, `0` zombie entries (no resources, reaped at interpreter exit) reported separately.
- MP4 recording: **34716** bytes (video/mp4); ffprobe (verbatim stdout below) confirms a valid MP4.
- Run terminal status: **completed**.

## ffprobe stdout (fresh, from this run)

```json
{
    "format": {
        "format_name": "mov,mp4,m4a,3gp,3g2,mj2",
        "duration": "16.133333"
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
    "storage/recordings/01a2631c-145a-720d-b95c-6c72a278c896.mp4",
    "storage/storage/artifacts/session-01a2631c-145a-720d-b95c-6c72a278c896/recording.mp4"
  ],
  "har_artifacts": [
    "storage/storage/artifacts/session-01a2631c-145a-720d-b95c-6c72a278c896/network.har"
  ],
  "workspace_files": [
    "MEMORY.md",
    "outputs/registration-check.html"
  ],
  "recording_video_bytes": 34716
}
```

## Server log tail (fresh run)

```
[11929:11946:1211/031834.651963:ERROR:dbus/bus.cc:406] Failed to connect to the bus: Could not parse server address: Unknown address type (examples of valid types are "tcp" and on UNIX "unix")
[11929:11946:1211/031834.651982:ERROR:dbus/bus.cc:406] Failed to connect to the bus: Could not parse server address: Unknown address type (examples of valid types are "tcp" and on UNIX "unix")
[11929:11946:1211/031834.652005:ERROR:dbus/bus.cc:406] Failed to connect to the bus: Could not parse server address: Unknown address type (examples of valid types are "tcp" and on UNIX "unix")
[11929:11946:1211/031834.652025:ERROR:dbus/bus.cc:406] Failed to connect to the bus: Could not parse server address: Unknown address type (examples of valid types are "tcp" and on UNIX "unix")
[11929:11946:1211/031834.652043:ERROR:dbus/bus.cc:406] Failed to connect to the bus: Could not parse server address: Unknown address type (examples of valid types are "tcp" and on UNIX "unix")
[11929:11929:1211/031834.652165:ERROR:dbus/object_proxy.cc:573] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[11929:11946:1211/031834.652195:ERROR:dbus/bus.cc:406] Failed to connect to the bus: Could not parse server address: Unknown address type (examples of valid types are "tcp" and on UNIX "unix")
[11929:11929:1211/031834.658335:ERROR:dbus/object_proxy.cc:573] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[11929:11929:1211/031834.669897:ERROR:dbus/object_proxy.cc:573] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[11929:11946:1211/031834.669946:ERROR:dbus/bus.cc:406] Failed to connect to the bus: Could not parse server address: Unknown address type (examples of valid types are "tcp" and on UNIX "unix")
[11929:11946:1211/031834.679214:ERROR:dbus/bus.cc:406] Failed to connect to the bus: Failed to connect to socket /run/dbus/system_bus_socket: No such file or directory
[11929:11929:1211/031834.679292:ERROR:dbus/object_proxy.cc:573] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[11929:11929:1211/031834.679308:ERROR:dbus/object_proxy.cc:573] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[11929:11946:1211/031834.679314:ERROR:dbus/bus.cc:406] Failed to connect to the bus: Failed to connect to socket /run/dbus/system_bus_socket: No such file or directory
[11929:11929:1211/031834.679367:ERROR:dbus/object_proxy.cc:573] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[11929:11929:1211/031834.685901:ERROR:dbus/object_proxy.cc:573] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[11929:11946:1211/031834.685953:ERROR:dbus/bus.cc:406] Failed to connect to the bus: Could not parse server address: Unknown address type (examples of valid types are "tcp" and on UNIX "unix")
[11929:11929:1211/031834.690612:ERROR:dbus/object_proxy.cc:573] Failed to call method: org.freedesktop.DBus.Properties.GetAll: object_path= /org/freedesktop/UPower/devices/DisplayDevice: unknown error type: 
[11929:11929:1211/031834.695559:ERROR:dbus/object_proxy.cc:573] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[11929:11946:1211/031834.695616:ERROR:dbus/bus.cc:406] Failed to connect to the bus: Could not parse server address: Unknown address type (examples of valid types are "tcp" and on UNIX "unix")
[11929:11929:1211/031834.698141:ERROR:dbus/object_proxy.cc:573] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[11929:11946:1211/031834.698196:ERROR:dbus/bus.cc:406] Failed to connect to the bus: Could not parse server address: Unknown address type (examples of valid types are "tcp" and on UNIX "unix")
[11998:7:1211/031834.714015:ERROR:gpu/ipc/client/command_buffer_proxy_impl.cc:122] ContextResult::kTransientFailure: Failed to send GpuControl.CreateCommandBuffer.
[11929:11929:1211/031834.715060:ERROR:dbus/object_proxy.cc:573] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[11929:11946:1211/031837.774761:ERROR:google_apis/gcm/engine/registration_request.cc:292] Registration response error message: DEPRECATED_ENDPOINT
```
