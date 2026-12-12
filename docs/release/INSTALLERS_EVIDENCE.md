# INSTALLERS_EVIDENCE — LBAP v2.0.0 (M12-05/06)

**Release:** https://github.com/kimpearce888/local-browser-agent-platform/releases/tag/v2.0.0
**Release id:** 479327792 · draft=false · prerelease=false · published by `release-installers.yml` on tag `v2.0.0` (commit `6926823`).

## Verified assets (GET /releases/tags/v2.0.0, 2026-12-12)

| Asset | OS | Bytes | MB |
| --- | --- | ---: | ---: |
| `LBAP_1.0.0_aarch64.dmg` | macOS (Apple Silicon) | 27,724,023 | 26.4 |
| `LBAP_1.0.0_x64-setup.exe` | Windows (NSIS) | 20,177,274 | 19.2 |
| `LBAP_1.0.0_amd64.AppImage` | Linux | 107,387,384 | 102.4 |
| `LBAP_1.0.0_amd64.deb` | Linux (bonus bundle) | 32,202,816 | 30.7 |

All four assets are real attached binaries, each well above the 5 MB floor.

## CI gates at release time

- `ci.yml` (LBAP CI & Zero-Stub Gate) run **48952276707** on `2bfaf5c`: **4/4 jobs GREEN** (Python Host Worker, Web Control Plane, Rust Build/Clippy/Tests, Agent State & Zero-Stub Gate).
- `release-installers.yml` workflow_dispatch run **48954078908** on `6926823`: **3/3 OS jobs GREEN** (macos dmg / windows nsis / ubuntu-22.04 appimage+deb) — artifacts-only dry run, no release published (tagName guarded on `github.ref_type == 'tag'`).
- `release-installers.yml` tag push run **48955685153** on tag `v2.0.0`: **GREEN**, published the release above.

## Fix trail that reached 3/3 (each fixed from the verbatim runner log)

1. uv sidecar URL used `-tar.gz` instead of `.tar.gz` (404) — `17fd0d0`; nested tar layout fixed in the same commit.
2. macOS build: linux-only `libc::ucred`/`SO_PEERCRED` in `agent-runtime` — replaced with `getpeereid` twin, `b1d42d5`.
3. Tauri v2 API drift in `apps/desktop` (missing `Manager` import, `prevent_exit` → `prevent_close`, `build(handle)` → `build(&handle)`) — `b1d42d5`; committed `apps/desktop/Cargo.lock`.
4. Windows runner: no `unzip` in git-bash, and `Expand-Archive` requires the `.zip` extension — `ab9e8d7`.
5. Windows compile: `netd.rs` bound via `TcpListener::bind(PathBuf)` (E0277) — now binds through `transport::bind` (ephemeral loopback + endpoint file), `f56f78d`.
6. CI Rust job: unused `Listener` import in `netd.rs` (clippy `-D warnings`) — `702ba8c` (this commit also un-gated the portable `supervisor` module, fixing the Windows E0432 there).
7. Windows compile: stale `#[cfg(unix)]` gates on `ipc_server`/`session_handler` mods in `agent-runtime` although M12-01 made both dual-transport portable — un-gated, `2bfaf5c`.
8. Windows compile: `tokio::net::TcpListener::bind` is ASYNC (unlike sync `UnixListener::bind`) used with `?` in a sync fn — bind via `std::net::TcpListener` + `from_std`, `6926823`.

## Downstream consumers

The desktop shell bundles the control plane in-process (`127.0.0.1:8674`, ephemeral fallback), auto-provisions Python 3.12 + the bundled worker on first launch via the pinned uv sidecar (`apps/desktop/binaries/uv-<target>`), and serves the React Studio from `ui/dist`.

## v2.0.1 (M13 — released 2026-12-12)

Release: https://github.com/kimpearce888/local-browser-agent-platform/releases/tag/v2.0.1
Build: tag push `v2.0.1` → `release-installers.yml` run 48992680555 — **3/3 OS jobs GREEN** (macOS aarch64 dmg, Windows nsis, Ubuntu appimage+deb), each hard-verifying the pinned uv sidecar's official SHA-256 before unpacking (D25) and carrying the provisioner fixes (D3).

Verified via GitHub API (release `LBAP v2.0.1 — native installers`, draft=false):

| asset | size |
| --- | --- |
| LBAP_2.0.1_aarch64.dmg | 27.80 MB |
| LBAP_2.0.1_amd64.AppImage | 107.51 MB |
| LBAP_2.0.1_amd64.deb | 32.36 MB |
| LBAP_2.0.1_x64-setup.exe | 20.25 MB |

Pre-release proofs at tag point (commit a44ea7c): CI 5/5 GREEN (incl. the new
`desktop-shell` compile check), `release_gate.py` exit 0 (6/6 steps, `lbap version`
= 2.0.1 in the extracted-deb smoke), hostile audit 65/65 + M13 keyed-server
battery 19/19 (`docs/qa/FINAL_ACCEPTANCE_AUDIT.md` VERDICT: PASS).

## v2.0.2 (security patch — released 2026-12-12)

Release: https://github.com/kimpearce888/local-browser-agent-platform/releases/tag/v2.0.2
Change: bundled `uv` sidecar **0.9.5 -> 0.13.15** in `release-installers.yml`, `ci.yml`
(sidecar step) and `astral-sh/setup-uv@v10.4.2` (`version: "0.13.15"`), still with strict
SHA-256 verification against the official `.sha256` release files on every OS build
(mismatch fails the build). `python/uv.lock` verified compatible with uv 0.13.15
(`uv sync --frozen` + ruff + pytest green with the real 0.13.15 binary).

Verified via GitHub API (release `LBAP v2.0.2 — native installers`, draft=false):

| asset | size |
| --- | --- |
| LBAP_2.0.2_aarch64.dmg | 24.46 MB |
| LBAP_2.0.2_x64-setup.exe | 17.88 MB |
| LBAP_2.0.2_amd64.AppImage | 104.32 MB |
| LBAP_2.0.2_amd64.deb | 28.62 MB |

Build: tag push `v2.0.2` -> `release-installers.yml` run 49040289653 — **3/3 OS jobs GREEN**
(macOS aarch64 dmg, Windows nsis, Ubuntu appimage+deb). Pre-release proofs at `1fdb9a2`:
CI **5/5 GREEN** (incl. `desktop-shell`), local battery fmt/clippy/test + ui suite +
`agent_status.py --strict` green, versions bumped to 2.0.2 across workspace, desktop crate,
tauri.conf, ui package(+lock), release_gate and the packaging test.
