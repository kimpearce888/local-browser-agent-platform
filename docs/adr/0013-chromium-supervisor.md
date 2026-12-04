# ADR-013: Pinned CfT Installer + Process-Group Chromium Supervisor (M1-03)

- **Date:** 2026-12-04
- **Status:** Accepted
- **Milestone / Task:** M1-03
- **Decider:** Autonomous Agent

## Context

PSD §3.3 requires Rust to manage pinned `Chromium for Testing` downloads
"verified SHA-256", own every process tree via process groups (Linux), use a
dedicated `user_data_dir`, enforce profile exclusive write leases, and tear
process trees down cleanly before releasing the lease. Two research findings
shaped the design:

1. **Google publishes NO per-artifact hashes.** Verified live on 2026-12-04
   against `known-good-versions-with-downloads.json` (2,683 versions, 5.5 MB
   metadata): every `downloads.chrome[*]` entry carries only
   `{platform, url}`. The "last-known-good-versions-with-downloads.json"
   endpoint likewise has no `sha256` key.
2. The sandbox executes the pinned artifact for real: CfT
   `158.0.8127.107/linux64/chrome-linux64.zip` (208,053,173 bytes) was
   downloaded, digested twice (independently with Python `hashlib` and
   `sha256sum`), extracted, and launched headless — it served
   `DevToolsActivePort` (port + browser WS path) successfully.

## Options Considered

1. **Option A: trust-and-pin-on-first-download.** Runtime computes the zip
   digest on first download and caches it. (Cons: TOFU — the first download
   is trusted without an out-of-band anchor.)
2. **Option B: digest pinned in a repo lockfile** (`browsers.lock.json`,
   embedded via `include_str!`), computed from an actual download at pin
   time by `scripts/fetch_cft_sha256.py` and re-verifiable by anyone.
   Runtime re-verifies EVERY download against the pin before extraction and
   re-hashes the cached binary on reuse (self-heals a corrupted cache).
   Version drift between lock and code is a hard error. **Chosen.**
3. **Option C: verify via Google's metadata only.** Impossible — the
   metadata has no digests (finding 1). Documented rather than faked.

## Decision

- **Pin:** CfT `158.0.8127.107`, `linux64` artifact
  `sha256 6cd5523dce2a8fe69e1578f36602afcee2ddda3d89ca8030abe25d60929353f7`
  (208,053,173 bytes). Other platforms are honestly unpinned (installer
  refuses instead of downloading unverified bytes).
- **Installer** (`chromium.rs`): injected fetch closure → digest verify →
  zip extract (`zip` 9.9.0, deflate-only features) → exec-bit repair over
  the whole install tree (a mode-dropping extractor makes
  `chrome_crashpad_handler` unexecutable and Chromium aborts at startup —
  observed live) → binary digest record (`install.sha256`) → cache reuse
  re-verifies the binary digest; corrupted cache self-heals by reinstall.
- **Detection** (`resolve_executable`): `LBAP_CHROMIUM_PATH` → PATH
  candidates → (only if allowed) pinned download. `allow_download=false`
  keeps gates hermetic; CI never downloads.
- **Supervisor** (`supervisor.rs`, POSIX): `CommandExt::process_group(0)`
  makes the child its own group leader (`pgid == pid`); `stop` =
  `try_wait` fast path → `killpg(SIGTERM)` grace loop → `killpg(SIGKILL)` →
  verified reap (we are the parent, so the kernel guarantees the reaping);
  the `core-domain::ProfileLease` write lease is released ONLY after
  verified exit, and `launch` refuses a free or foreign-held lease before
  spawning anything. Failed launches (no `DevToolsActivePort` in time) reap
  the tree before erroring; unscoped `Drop` is a best-effort `SIGKILL`
  orphan guard, never the normal path.
- **M1-04 note:** the supervisor already exposes `cdp_port`/`ws_path` from
  `DevToolsActivePort`; the CDP gateway/multiplexer (M1-04) consumes the
  handle — no supervisor rework expected.

## Consequences & Verification

- Positive impacts: reproducible, digest-verified browser installs; whole
  process trees die together (no orphaned renderers); lease state can never
  lie about a live browser; tests are hermetic (no network, no real browser
  required) while the real binary path is proven by a live smoke test.
- Trade-offs: POSIX-only supervisor for now (Windows Job Objects deferred to
  a Windows-gate milestone); `reqwest::blocking` downloads ~200 MB once per
  pinned version into the XDG cache.
- Pitfall recorded (#16): Python `zipfile.extractall` drops Unix modes —
  the live probe reproduced a crashpad `posix_spawn … Permission denied`
  crash until exec bits were restored; the Rust installer now repairs modes
  over the whole tree after extraction.
- Automated test(s): 17 new `browser-runtime` tests (lock parse/malformed/
  drift, metadata lookup, SHA accept/tamper, full offline install flow,
  tampered-zip refusal before extraction, cache reuse + self-heal,
  unpinned-platform refusal, detection, dedicated user_data_dir + symlink
  refusal, DevToolsActivePort read/timeout, whole-group teardown incl.
  grandchild death check, SIGTERM-ignoring escalation, already-dead reap,
  lease enforcement) — **workspace total 92 tests exit 0**; live smoke
  `live_chromium_smoke_when_available` passed against real CfT
  158.0.8127.107 (launch → DevToolsActivePort → stop → lease released).
