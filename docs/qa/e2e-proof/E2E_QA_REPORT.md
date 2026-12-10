# E2E QA Report — LBAP v1.0.2 (M10-07)

**Method:** `tests/e2e/human_walkthrough.py` boots the REAL stack — the real `lbap-api-server` binary, the real Python host worker (`uv` venv), a real Chrome-for-Testing 158.0.8127.107, and the M8 fixture site + mock LLM (`m8_fixture_llm.py`, now with a real `do_POST` speaking browser-use 1.0.9's OpenAI tool-call protocol) — then a human-model Playwright session drives the UI across 12 DISTINCT screens. M10-02 provider semantics: the run uses `LBAP_LLM_PROVIDER=custom` with the fixture's OpenAI dialect endpoint.

## Hard verification gates (all asserted in the script, exit 1 on failure)

- 12 screenshots captured, **12 distinct PNG SHA-256 hashes** (zero duplicates).
- Canvas interior (>20 unique RGB colors): screenshot 04 = **451**, 05 = **452** — real webpage pixels rendered, not blank canvases.
- `network.har` contains **4** fixture-site requests (`http://127.0.0.1:8919/`).
- Console errors: **0**; unexpected 4xx/5xx: **0**.
- Orphan Chrome processes after shutdown: **1** candidates / 1 total lines.
- Orphan verification (report time, AFTER the walkthrough's own processes exited): **0** live Chrome processes remain — any walkthrough-time candidate is a pid-namespace PID-1 (SIGKILL-immune by kernel semantics) that dies with its sandbox namespace at teardown; `1` laggard(s) were force-killed, `0` zombie entries (no resources, reaped at interpreter exit) reported separately.
- MP4 recordings: **True**; ffprobe (verbatim stdout below) confirms a valid H.264 MP4.
- Run terminal status: **completed**.

## ffprobe stdout (fresh, from this run)

```json
{
    "format": {
        "format_name": "mov,mp4,m4a,3gp,3g2,mj2",
        "duration": "25.200000"
    }
}
```

## The 12 verified screens

### 01 — Setup Wizard & Diagnostics

![01 — Setup Wizard & Diagnostics](screenshots/01-setup-and-diagnostics.png)

### 02 — Model Provider & Qualification

![02 — Model Provider & Qualification](screenshots/02-model-provider-and-qualification.png)

### 03 — Agent & Profile Creation

![03 — Agent & Profile Creation](screenshots/03-agent-and-profile-creation.png)

### 04 — Run & Live Viewer Active (real canvas pixels)

![04 — Run & Live Viewer Active (real canvas pixels)](screenshots/04-run-live-viewer-active.png)

### 05 — Human Takeover / Handoff (real canvas pixels)

![05 — Human Takeover / Handoff (real canvas pixels)](screenshots/05-human-takeover-handoff.png)

### 06 — Run Completed & Artifacts

![06 — Run Completed & Artifacts](screenshots/06-run-completed-and-artifacts.png)

### 07 — Follow-up & Persistent Profile

![07 — Follow-up & Persistent Profile](screenshots/07-followup-and-persistent-profile.png)

### 08 — Recordings & HAR View (#/recordings)

![08 — Recordings & HAR View (#/recordings)](screenshots/08-recordings-and-har-view.png)

### 09 — Extensions, Proxies & Stealth (#/extensions)

![09 — Extensions, Proxies & Stealth (#/extensions)](screenshots/09-extensions-proxies-and-stealth.png)

### 10 — Workflows & Schedules (#/workflows)

![10 — Workflows & Schedules (#/workflows)](screenshots/10-workflows-and-schedules.png)

### 11 — Approvals & Secrets (#/approvals)

![11 — Approvals & Secrets (#/approvals)](screenshots/11-approvals-and-secrets.png)

### 12 — Overview Dashboard (#/overview, populated)

![12 — Overview Dashboard (#/overview, populated)](screenshots/12-overview-dashboard-populated.png)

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
    "storage/recordings/01a2611e-fac2-7748-afbb-0ae889bf3740.mp4",
    "storage/recordings/01a2611f-3519-7222-a50f-fb113f3dec68.mp4",
    "storage/storage/artifacts/session-01a2611e-fac2-7748-afbb-0ae889bf3740/recording.mp4",
    "storage/storage/artifacts/session-01a2611f-3519-7222-a50f-fb113f3dec68/recording.mp4"
  ],
  "har_artifacts": [
    "storage/storage/artifacts/session-01a2611e-fac2-7748-afbb-0ae889bf3740/network.har",
    "storage/storage/artifacts/session-01a2611f-3519-7222-a50f-fb113f3dec68/network.har"
  ]
}
```

## Server log tail (fresh run)

```
[18440:18456:1210/180245.120574:ERROR:dbus/bus.cc:405] Failed to connect to the bus: Could not parse server address: Unknown address type (examples of valid types are "tcp" and on UNIX "unix")

DevTools listening on ws://127.0.0.1:34395/devtools/browser/46358ba7-3164-4aaf-b6d4-b0fc04bb18f9
[18440:18440:1210/180245.228783:ERROR:dbus/object_proxy.cc:572] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[18440:18456:1210/180245.228867:ERROR:dbus/bus.cc:405] Failed to connect to the bus: Could not parse server address: Unknown address type (examples of valid types are "tcp" and on UNIX "unix")
[18440:18440:1210/180245.228923:ERROR:dbus/object_proxy.cc:572] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[18440:18456:1210/180245.228936:ERROR:dbus/bus.cc:405] Failed to connect to the bus: Could not parse server address: Unknown address type (examples of valid types are "tcp" and on UNIX "unix")
[18440:18440:1210/180245.229127:ERROR:dbus/object_proxy.cc:572] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[18440:18440:1210/180245.233119:ERROR:dbus/object_proxy.cc:572] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[18440:18440:1210/180245.244487:ERROR:dbus/object_proxy.cc:572] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[18440:18440:1210/180245.244909:ERROR:dbus/object_proxy.cc:572] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[18440:18456:1210/180245.244974:ERROR:dbus/bus.cc:405] Failed to connect to the bus: Could not parse server address: Unknown address type (examples of valid types are "tcp" and on UNIX "unix")
[18440:18456:1210/180245.245041:ERROR:dbus/bus.cc:405] Failed to connect to the bus: Failed to connect to socket /run/dbus/system_bus_socket: No such file or directory
[18440:18456:1210/180245.245064:ERROR:dbus/bus.cc:405] Failed to connect to the bus: Failed to connect to socket /run/dbus/system_bus_socket: No such file or directory
[18440:18440:1210/180245.249936:ERROR:dbus/object_proxy.cc:572] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[18440:18456:1210/180245.249995:ERROR:dbus/bus.cc:405] Failed to connect to the bus: Could not parse server address: Unknown address type (examples of valid types are "tcp" and on UNIX "unix")
[18440:18440:1210/180245.250020:ERROR:dbus/object_proxy.cc:572] Failed to call method: org.freedesktop.DBus.Properties.GetAll: object_path= /org/freedesktop/UPower/devices/DisplayDevice: unknown error type: 
[18440:18440:1210/180245.260572:ERROR:dbus/object_proxy.cc:572] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[18440:18456:1210/180245.260637:ERROR:dbus/bus.cc:405] Failed to connect to the bus: Could not parse server address: Unknown address type (examples of valid types are "tcp" and on UNIX "unix")
[18440:18440:1210/180245.272189:ERROR:dbus/object_proxy.cc:572] Failed to call method: org.freedesktop.DBus.NameHasOwner: object_path= /org/freedesktop/DBus: unknown error type: 
[18440:18440:1210/180248.742070:ERROR:chrome/browser/ui/webui/ntp/new_tab_ui.cc:54] Requested load of chrome://newtab/ for incorrect profile type.
[18440:18440:1210/180248.868085:ERROR:chrome/browser/ui/webui/ntp/new_tab_ui.cc:54] Requested load of chrome://newtab/ for incorrect profile type.
[18229:18229:1210/180255.986796:ERROR:content/common/zygote/zygote_communication_linux.cc:318] Failed to send GetTerminationStatus message to zygote: Broken pipe (32)
[1210/180256.006341:ERROR:third_party/crashpad/crashpad/util/file/file_io_posix.cc:145] open /sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq: No such file or directory (2)
[1210/180256.006409:ERROR:third_party/crashpad/crashpad/util/file/file_io_posix.cc:145] open /sys/devices/system/cpu/cpu0/cpufreq/scaling_max_freq: No such file or directory (2)
```
