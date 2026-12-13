## M12 RELEASED — v2.0.0 LIVE: CI 4/4 + installers 3/3 GREEN, release verified (2026-12-12)
**Release:** https://github.com/kimpearce888/local-browser-agent-platform/releases/tag/v2.0.0
**Assets (all >5MB, verified via GET /releases/tags/v2.0.0):** LBAP_1.0.0_aarch64.dmg (26.4 MB),
LBAP_1.0.0_x64-setup.exe (19.2 MB), LBAP_1.0.0_amd64.AppImage (102.4 MB), LBAP_1.0.0_amd64.deb
(30.7 MB). Full evidence + 8-step fix trail: docs/release/INSTALLERS_EVIDENCE.md.

**Gates at release:** ci.yml run 48952276707 (2bfaf5c) 4/4 GREEN; release-installers runs
48954078908 (6926823, dispatch dry-run) and 48955685153 (tag v2.0.0) 3/3 OS GREEN. Battery
round 5: 10 PASS / 0 FAIL. FINAL_ACCEPTANCE_AUDIT.md VERDICT: PASS (65/65, 10 PNGs).

**Key portability fixes landed (see INSTALLERS_EVIDENCE for the verbatim-log trail):**
cargo fmt import order; uv sidecar URL + nested tar + Expand-Archive .zip; macOS getpeereid
twin (ucred is linux-only); Tauri v2 API (Manager import, prevent_close, &handle) +
apps/desktop/Cargo.lock committed; netd transport::bind; supervisor + agent-runtime
ipc_server/session_handler mods UN-GATED (dual transport lives inside); windows IPC bind
via std TcpListener + from_std (tokio TcpListener::bind is async). tagName guarded on
github.ref_type==tag — workflow_dispatch builds artifacts WITHOUT publishing.

**NEXT TURN:**
1. Optional: `git_sync.py --tag v2.0.0-verified` only if a second verification tag is wanted
   (v2.0.0 already publishes the installers; do NOT re-tag casually — it re-triggers a release).
2. M12 follow-ups if any: README hero/installer links, download page polish.
3. Otherwise the platform is DONE through M12: zero-docker, desktop shell, bootstrap
   provisioner, native installers on all 3 OSes.

---

## M12 TURN 1 (HISTORICAL) — Phase A fixes pushed (bd0c35d); M12-01..04 scaffolded
**Pushed:** 289039d (Phase A + M12-01..04), bd0c35d (3 CI-log fixes).

**Phase A (done):** multiplexer interval_at root-caused + 10/10 runs green; ci.yml setup-uv
pinned v10.4.2 (the v10 MAJOR tag does not exist upstream — exact version required) +
python3 -m pip; stray target/.venv SYMLINKS untracked (the CI Rust-job killer: a dangling
symlink named `target` in the checkout made cargo's create_dir fail "Not a directory");
audit doc image paths now docs/qa-relative; release_gate.py rewritten (iam CLI gone ->
real server bootstrap: /api/v1/meta health + local-api-key + 401/200 auth enforcement);
TODO scratch bullets closed.

**M12 (scaffolded, compiling, tests green locally):**
- M12-01: Dockerfile/compose deleted (+compose test, README zero-docker); keyring per-OS
  target tables (secrets-vault); supervisor Windows twins (taskkill /F /T,
  CREATE_NEW_PROCESS_GROUP) — launch/stop now portable; runner.rs process_group gated;
  IPC dual transport (UDS unix / ephemeral loopback TCP endpoint file windows) both in
  crates/agent-runtime/src/ipc_server.rs AND python/host_worker/ipc_client.py; netd.rs
  transport alias; chromium.rs CfT layouts for linux64/linux-arm64/mac-arm64/mac-x64/win64.
- M12-02: apps/desktop Tauri v2 shell (own workspace, EXCLUDED from root workspace);
  in-process api_server::spawn_serve_with on 8674 with ephemeral fallback; tray Open/Quit;
  1440x900; tauri.conf frontendDist ../../ui/dist; resources = python/pyproject+uv.lock+
  host_worker; generated icon set (icns/ico/png).
- M12-03: /api/v1/runtime/bootstrap + /status — REAL provisioner VERIFIED LIVE on this
  machine (uv python install 3.12 + uv sync --frozen of the bundled worker -> provisioned);
  first-run light-mode overlay in ui (RuntimeProvisionOverlay, polls + auto-starts).
- M12-04: .github/workflows/release-installers.yml — 3-OS native matrix (macos dmg /
  windows nsis / ubuntu-22.04 appimage+deb), pinned uv sidecar download per triple,
  tauri-action uploads to the tag's Release.

**CI run 48937109251 (commit 289039d) failed on 3 — ALL FIXED in bd0c35d:**
setup-uv@v10 missing (pinned v10.4.2); agent-runtime test UnixStream import (cfg(unix)
tests reference the type directly — import added inside mod tests); redundant closure
runtime.rs:272 (CI clippy is newer than local — rustc updated to 1.100.1 locally, clippy
0 errors after the fixes).

**NEXT TURN:**
1. Poll CI run for bd0c35d until 4/4 GREEN (GitHub API actions/runs).
2. Gates battery round 5 (running at turn end; check /tmp/gates-battery.log — the rollup
   dedupes to latest-per-gate) -> python3 scripts/gen_final_acceptance_doc.py -> VERDICT PASS.
3. Commit evidence + push + `python3 scripts/git_sync.py --tag v2.0.0-verified` (Phase A close).
4. M12-05/06: the tag push triggers release-installers.yml automatically (v* filter) — poll
   the 3 OS jobs, read logs on failure, fix (mac: no system deps needed; windows: NSIS;
   linux: webkit2gtk-4.1 libs installed by the workflow). Watch tauri-action projectPath:
   apps/desktop + the uv-<triple> sidecar download step. Record installer filenames+sizes in
   docs/release/INSTALLERS_EVIDENCE.md + README install steps (already drafted).
**Env:** rustup + `cd ui && npm install && npm run build` after every sandbox reset.


## ADDENDUM (turn-end CI state, cf9eac0)
- CI run 48939206781 (cf9eac0): 3/4 jobs GREEN (Python, Web-UI, Zero-Stub Gate PASS).
  ONLY "Rust Build, Clippy & Tests" fails — and it dies EARLY (~seconds after start,
  exit 1 around the rust-toolchain setup step, log /tmp/ci-rust2.log 28KB).
  NEXT: fetch the FULL job log (actions/jobs/<id>/logs), find the exact failing command
  (suspect: the rust-toolchain/fmt invocation or a stale CI step ordering — the local
  clippy is 0-error on the SAME commit, so this is likely a CI-only setup issue, NOT
  a code error).
- After CI 4/4 GREEN: `python3 scripts/git_sync.py --tag v2.0.0-verified` (the tag push
  auto-triggers release-installers.yml) -> poll the 3 OS jobs (M12-05/06) ->
  docs/release/INSTALLERS_EVIDENCE.md.
- Local evidence (all on cf9eac0): clippy 0 errors, pytest all green (notices regenerated,
  406 pkgs), audit doc VERDICT PASS 65/65 with 10 PNGs, provisioner verified LIVE.

## v2.0.2 handover (2026-12-12 — security patch release, CLOSED)

- Scope: ONLY the bundled `uv` sidecar bump 0.9.5 -> 0.13.15 + version 2.0.2. Zero new features.
- Pins: `UV_VERSION: "0.13.15"` in release-installers.yml + ci.yml (sidecar steps, SHA-256
  verified against official .sha256 files), and `astral-sh/setup-uv@v10.4.2` with
  `version: "0.13.15"` in the python-worker job.
- Commits: 3346ec8 (uv pin + 2.0.2 versions) -> 1fdb9a2 (THIRD_PARTY_NOTICES.md regenerated
  from cargo metadata — CI caught the drift; run `python3 packaging/gen_notices.py` after any
  version bump) -> tag v2.0.2.
- CI 5/5 GREEN at 1fdb9a2 (incl. desktop-shell). Release run 49040289653: 3/3 OS GREEN.
- Release verified via API: LBAP_2.0.2_aarch64.dmg 24.46 MB / x64-setup.exe 17.88 MB /
  amd64.AppImage 104.32 MB / amd64.deb 28.62 MB — all > 5 MB.
  https://github.com/kimpearce888/local-browser-agent-platform/releases/tag/v2.0.2

---

## v2.0.3 FINAL POLISH RELEASED & VERIFIED (2026-12-13)
**Release:** https://github.com/kimpearce888/local-browser-agent-platform/releases/tag/v2.0.3
**Assets (all >5MB, verified via GET /releases/tags/v2.0.3):** LBAP_2.0.3_aarch64.dmg (23.3 MB),
LBAP_2.0.3_x64-setup.exe (17.1 MB), LBAP_2.0.3_amd64.AppImage (99.5 MB), LBAP_2.0.3_amd64.deb (27.3 MB).

**Gates:** ci.yml run 49074791031 (3523283) **5/5 GREEN** incl. the new route-contract guard step;
release-installers run 49075234078 (tag v2.0.3) **3/3 OS GREEN**. FINAL_ACCEPTANCE_AUDIT.md
VERDICT: PASS (75/75 — 9 Configuration tabs incl. B1 proxy CRUD, ZDR status+maintenance,
fill-credential HTTP 200; 0 console errors, 0 unexpected 4xx/5xx; keyed battery 19/19; 10 PNGs).
Local battery: fmt/clippy/cargo test 493/493 (+ async-panic regression test), ruff+pytest 120/120,
UI typecheck/lint/test/build, route contract 61 routes/0 missing, release_gate 6/6,
sdk harness 0 FAIL, agent_status --strict.

**Fixed in v2.0.3:** B1 (UI proxy routes), B2 (core coredump), B3 (stale doc-comments),
async-blocking runtime panic in the fill broker (spawn_blocking + regression test),
executions-list 400 (optional workflowId + global recent list), fill-credential wired
(CLI/MCP 24 tools/Studio popover), ZDR diagnostics surface, AUDIT/ROADMAP competitor notes
corrected, versions 2.0.3 across workspace+desktop+ui+packaging. stripe-link KEPT (v4 compat).
