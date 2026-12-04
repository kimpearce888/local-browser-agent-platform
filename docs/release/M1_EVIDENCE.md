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
