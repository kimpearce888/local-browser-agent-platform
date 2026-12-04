# Milestone 1 — End-to-End Test Evidence (append per task; final review at M1 completion)

## M1-03 — Chromium supervisor: pinned CfT install + process-group teardown (2026-12-04)

### Real-download pin verification (no invented hashes)
- Google CfT metadata audited live: `known-good-versions-with-downloads.json`
  (2,683 versions) — download entries carry `{platform, url}` only, **no
  sha256**. Same for `last-known-good-versions-with-downloads.json`.
- Pinned artifact downloaded for real:
  `https://storage.googleapis.com/chrome-for-testing-public/158.0.8127.107/linux64/chrome-linux64.zip`
  → 208,053,173 bytes → **SHA-256
  `6cd5523dce2a8fe69e1578f36602afcee2ddda3d89ca8030abe25d60929353f7`**
  computed twice independently (Python hashlib + `sha256sum`) and committed
  in `crates/browser-runtime/browsers.lock.json` (embedded via
  `include_str!`).

### Live binary smoke (real Chromium, not a mock)
- Extracted the pinned zip in the sandbox; headless launch initially ABORTED
  (`posix_spawn chrome_crashpad_handler: Permission denied`) — root cause:
  the Python extractor dropped Unix modes. Restoring exec bits fixed it;
  the Rust installer now repairs exec bits over the whole install tree
  (pitfall #16).
- With exec bits right, headless Chromium 158.0.8127.107 launched and wrote
  `DevToolsActivePort` (port + `/devtools/browser/<uuid>` WS path) —
  dbus errors in the log are non-fatal noise.
- `cargo test -p browser-runtime live_chromium_smoke_when_available` with
  `LBAP_CHROMIUM_PATH=<pinned binary>`: **ok** — launch with acquired
  `ProfileLease` → DevToolsActivePort parsed → `stop` reaped the tree →
  lease released.

### Gate runs (all exit 0)
- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace` → **92 passed, 0 failed** (browser-runtime 3→20)
- Hermetic CI parity: without `LBAP_CHROMIUM_PATH` the live smoke reports
  an honest SKIP; no download runs in CI (`allow_download=false`).
- `uv run --frozen ruff check .` + `pytest` → 21 passed;
  `pnpm typecheck && lint && test && build` → green (2 tests).
- `python3 scripts/agent_status.py --strict` → PASSED (0 stubs).

### Off-line installer flow proof (fixture zips, no network)
- Digest gate refuses a single flipped byte BEFORE any extraction; cache
  reuse performs zero refetch; a corrupted cached binary self-heals via a
  fresh verified download; unpinned platform / version drift are refused.
- Process-group tests prove grandchild death (`/proc/<pid>` gone) after
  teardown and SIGTERM-ignoring trees escalate to SIGKILL within grace.

## M1-04 — Authenticated CDP Gateway + single screencast multiplexer (2026-12-04)

### Protocol facts established
- Browser-wide DevTools socket requires `Target.getTargets` →
  `Target.attachToTarget(flatten=true)` before any `Page.*` command; the
  gateway performs this handshake exactly once and routes with the cached
  `sessionId` (test asserts the second command reuses it — one handshake).
- Multiplexer subscribes to gateway events BEFORE sending
  `Page.startScreencast` — the first frame can never be lost to a subscribe
  race (structural guarantee, documented in ADR-014).

### Real WebSocket I/O tests (no Chromium, no network)
- `cdp/mock.rs`: in-process WS CDP server with scripted actions
  (`Emit`/`ExpectMethod`+capture/`ExpectMethodError`/`Barrier`);
  protocol violations are recorded and asserted empty.
- Gateway: attach handshake + session routing; scope enforcement end-to-end
  (Viewer denied `Runtime.evaluate`, allowed `Input.insertText`; Agent
  denied `Page.startScreencast`); unknown/revoked tokens rejected; events
  broadcast to multiple subscribers with sessionId; remote CDP errors
  surface as typed errors; connection drop fails pending + `is_closed()`;
  non-loopback (incl. `169.254.169.254`) refused before any I/O.
- Multiplexer: config captured on the wire (jpeg/60/1280x720/everyNth);
  frame fans out to viewer+recorder and is acked by `frameId`; double
  activate refused; deactivate → `Page.stopScreencast`; 4 frames into a
  capacity-2 channel → first recv is `Lagged(2)` then f3/f4, with ALL 4
  acks delivered (bounded backpressure without starving the encoder);
  unrelated events ignored without breaking the pump.

### Gate runs (all exit 0)
- `cargo fmt --check`, `cargo clippy --workspace --all-targets -D warnings`
- `cargo test --workspace` → **114 passed, 0 failed** (browser-runtime 20→42)
- Python ruff+pytest 21; UI typecheck/lint/2 tests/build; strict PASS.
