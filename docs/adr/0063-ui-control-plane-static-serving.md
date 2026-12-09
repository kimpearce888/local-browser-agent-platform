# ADR-063: UI Control Plane Writes & Static Serving (M7-08)

## Context
The UI shipped read-only with `disabledMutation` placeholders; the
server did not serve the built UI at all.

## Decision
- **Static serving** (`static_files.rs`): the api-server serves
  `ui/dist` at `/` with SPA fallback. `LBAP_UI_DIST` overrides the dir;
  conventional locations are probed (incl. `../../ui/dist` for test
  CWDs). Traversal-safe resolution (canonical-path prefix check); asset
  404s stay honest JSON; API paths NEVER fall back to index.html.
- **Every `disabledMutation` is gone** (views.ts): real mutation rows
  wired to the same v4 API the tests drive —
  - Profiles: `POST /api/v4/profiles {name}` (both empty-state and
    table sites),
  - Runs: `POST /api/v4/runs {task, model}`,
  - Browsers: `POST /api/v4/browsers {task}` launch.
  Server refusals render inline; the server is the law.
- **Human input is real**: pointer/wheel/keyboard events on the viewer
  canvas map to the viewer protocol (`mouseEventToInput` /
  `wheelEventToInput` / insert_text / key) and are dispatched
  server-side ONLY while the human holds the control lease. Buttons:
  Take control / Return to agent / Open native window (the standalone
  live page at `/api/v1/viewer/{session}/live`).
- **controlPlane.ts** grows the write surface (`createProfile`,
  `createRun`, `launchBrowser`, `stopBrowser`) plus reads for the new
  M7 surfaces (`stealth`, `webhooks`, `webhookDeliveries`).

## Rejected
- A separate web server for the UI (one process, one port, one origin).
- Serving index.html for API paths (would hide honest 404s).
- Client-side stubs for refusals (the server's error body renders).

## Verification
- UI: tsc --noEmit clean, eslint clean, vite build 0 placeholders
  (`grep -c disabledMutation` = 0), bundle 17.7 kB.
- REAL e2e: `/` serves the built HTML (mounts `<main id=app>`), a
  client-side route falls back to index.html, a missing asset and an
  unknown API path are honest 404s; the full 6-leg suite stays green;
  workspace clippy 0.
