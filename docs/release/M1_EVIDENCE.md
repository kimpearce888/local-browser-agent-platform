# Milestone 1 Acceptance Evidence (M1-11, ADR-021)

- **Gate:** `M1-11` — one automated end-to-end run over the REAL stack
  (`LBAP_M1_GATE=1 cargo test -p acceptance --test m1_gate`)
- **Verified at:** 2026-12-05 16:41 UTC on commit `358e9d4936e1735596a9f673d30a52f34b0a703d`
- **Result:** `M1 GATE PASSED` — all legs green, gate wall time
  7045 ms, 12 fixture-LLM requests recorded
- **Chromium:** pinned CfT `158.0.8127.107`,
  installed + sha256-verified by `ChromiumInstaller` (cache re-verified every run)
- **LLM:** in-process OpenAI-compatible fixture (request-recording; scripted
  responses for agent turns only — the `finish` delivery tool detection;
  qualification/judge probes take generic shapes)
- **Worker:** real `uv run python -m host_worker.worker --serve` subprocess over
  the real lbap.ipc.v1 Unix socket (token file, env contract, self-checks on)

## Gate legs (exact recorded output)

| Leg | Recorded result |
|---|---|
| `setup.chromium` | pinned CfT 158.0.8127.107 → /home/z/.cache/lbap-gate-browsers/chromium-158.0.8127.107/chrome-linux64/chrome |
| `setup.storage` | /tmp/.tmp0U5qHQ/control_plane.sqlite |
| `setup.fixture_llm` | 127.0.0.1:42075 |
| `qualify` | reachable=true chat=true tool_calling=true structured_json=true vision_screenshot=true streaming_cancel=true |
| `run.chromium` | http://127.0.0.1:36749; page ws: ws://127.0.0.1:36749/devtools/page/DDE934FD6A04B8B1488FE0E823E3E2CE |
| `viewer` | human lease + real screencast frame + input ack over :36929 |
| `run.worker` | two runs, same runner |
| `run.storage` | 2 completed runs; 9 events on run[0] |
| `restart` | same user_data_dir; link persisted |
| `cleanup` | zero orphans |
| `telemetry` | loopback-only by construction; 12 fixture requests recorded; ANONYMIZED_TELEMETRY=false + BROWSER_USE_NO_UPDATE_CHECK=1 + no cloud key |

## What each leg proves

1. **setup** — chromium resolution honors `LBAP_CHROMIUM_PATH` → PATH → pinned
   CfT download (sha256-verified); storage migrations apply on a fresh Db;
   fixture LLM binds loopback.
2. **qualify** — the real `host_worker.qualification` subprocess produces a
   capability record with **all six capabilities true** against the fixture
   (reachable, chat, tool_calling, structured_json, vision_screenshot,
   streaming_cancel) — the spec carries `vision: true` so the VLM path is
   probed, not skipped.
3. **run.chromium + viewer** — supervisor-launched Chromium; the attach pump
   (`CdpGateway::connect_page` → `ScreencastMultiplexer` → `ViewerState.frames`)
   delivered REAL screencast JPEG frames to the WS client; human
   `take_control` → lease=human → real `Input.dispatchMouseEvent` acked → release.
4. **run.worker / run.storage** — two runs through the real IPC protocol
   (env task + `task.push` follow-up on the SAME AgentRunner — browser-use
   `add_new_task()` continuation, each completed in one step); both persisted
   through the legal state graph (2 completed run rows; 9 events on run[0]).
5. **restart** — supervisor stop → relaunch on the SAME profile dir
   (`user_data_dir` identical); `profile_sessions` link persisted.
6. **cleanup** — `/proc` scan: zero orphan processes referencing the profile dir.
7. **telemetry** — every endpoint the worker/qualification ever touched is
   loopback by construction; env hostile to telemetry
   (`ANONYMIZED_TELEMETRY=false`, `BROWSER_USE_NO_UPDATE_CHECK=1`, no
   `BROWSER_USE_API_KEY`); the only non-loopback fetch in the whole gate is
   the CfT download in setup (provisioning, not telemetry).

## Protocol-level defects the gate caught and fixed (with tests)

1. **CfT 140+ headless refuses page-domain sessionId routing on the
   browser-wide socket** (`-32601`; zero events) → `CdpGateway::connect_page`
   (no attach, no sessionId injection) + `chromium::discover_page_ws_url`;
   unit-tested (`direct_page_socket_never_routes_session_ids`).
2. **Screencast must bind BEFORE navigation** — cross-process nav detaches the
   page (`-32000` "Not attached to an active page"). Order encoded in the probe.
3. **Chromium 158 changed the screencast wire**: `Page.screencastFrame` now
   carries an integer frame number as `params.sessionId` (no string
   `frameId`) and `screencastFrameAck` wants `{"sessionId": <int>}`
   (verified against the live `/json/protocol` schema). `ScreencastFrame`
   now decodes BOTH generations; ack follows the wire generation;
   unit-tested (`screencast_frame_decodes_chromium_158_shape`).
4. **`bye` (empty task queue) closes the connection** — the worker's polite
   `shutdown` then hit a broken pipe. `bye` now means "queue empty"; the
   session ends via the worker's own `shutdown`.
5. **`ProfileStore::create` generated its own id** while the supervisor
   derives `user_data_dir` from the profile id → `create_with_id`
   (idempotent per id) for supervisor-driven launches.
6. **Attach pump died silently on broadcast Lagged** → now skips dropped
   frames and keeps the stream alive.

## Reproduction

```bash
LBAP_M1_GATE=1 \
  M1_CFT_ZIP=/tmp/cft.zip \            # optional pre-fetched archive
  M1_GATE_BROWSERS_ROOT=~/.cache/lbap-gate-browsers \
  M1_RECORD_OUT=/tmp/m1_gate_requests.json \
  M1_EVIDENCE_OUT=/tmp/m1_gate_evidence.json \
  cargo test -p acceptance --test m1_gate -- --nocapture
```

CI runs the hermetic battery only (CI runner sandboxes cannot launch
Chromium headlessly — learned at M1-08); this gate is the local
Milestone 1 acceptance record. Raw evidence JSON: `/tmp/m1_gate_evidence.json`
at verification time (reproduced by the command above); wire-capture:
`/tmp/m1_gate_requests.json`.
