# Architecture Decision Log — LBAP v5.0

| ADR | Date | Status | Title & Core Rationale |
|---|---|---|---|
| ADR-001 | 2026-12-05 | Accepted | **Retain Upstream Python `browser-use` (`>=1.0.11`)** — Preserve full Python REPL, `browser-harness`, raw CDP, `Tools`, and `SKILL.md` compatibility; Rust supervises processes, state, APIs, and security. |
| ADR-002 | 2026-12-05 | Accepted | **Rust-Owned Chromium + `Browser(cdp_url=...)`** — Rust controls launch flags, profiles, extensions, proxies, and process trees; Python never spawns unmanaged browsers. |
| ADR-003 | 2026-12-05 | Accepted | **Single Rust CDP Frame & Event Multiplexer** — Prevents `Page.startScreencast` collisions between Live Viewer, Wall-Clock-Paced MP4 Recorder, and HAR Capture. |
| ADR-004 | 2026-12-05 | Accepted | **Decoupled Split Sandbox + Split-Plane Egress Proxy** — Fixes Ubuntu 24.04 AppArmor/Chromium sandbox deadlock, isolates browser cookies from Python REPL, and bridges local LLM inference safely. |
| ADR-005 | 2026-12-05 | Accepted | **Cross-Platform Local Web Control Plane (+ Optional Desktop Wrapper)** — Unlocks macOS Apple Silicon, Windows, and Linux local-LLM users and natively powers LAN share links and cluster admin. |
| ADR-006 | 2026-12-05 | Accepted | **Lean 8-Crate Workspace + 4 Shippable Milestones** — Replaces unbuildable 64-crate one-shot monolith with clean vertical milestones verified end-to-end. |
| ADR-007 | 2026-12-05 | Accepted | **Drop Non-Core Bloat from Core Scope** — Exclude Firefox/WebKit Playwright engines, macOS iMessage bridge, SAML 2.0/SCIM, `x402` SaaS billing clones, and custom Ed25519 updater. |
| ADR-008 | 2026-12-05 | Accepted | **SQLite First (M1–M3), PostgreSQL + S3 Optional (M4)** — Eliminates dual-dialect SQLx drift while keeping clean repository traits for M4 server/cluster mode. |
| ADR-009 | 2026-12-05 | Accepted | **Pin `browser-use==1.0.9` (Verified Latest Stable)** — `1.0.11` does not exist on PyPI; locking a fictional version would violate the zero-unverified-claims law. Exact upstream transitive pins locked via `uv.lock`; re-verify when >=1.0.11 ships. |
| ADR-010 | 2026-12-05 | Accepted | **Rust Workspace Baseline: Minimal Per-Crate Deps, Verified Versions** — axum 0.8.9 / tokio 1.54.1 / thiserror 2 / uuid v7 1.29.3 / clap 4.6.10 etc. (rmcp 3.12.1, sqlx 0.9.1, reqwest 0.13.5 verified and deferred to M2/M4 milestones that use them) to keep 2-core gate builds fast. |
| ADR-011 | 2026-12-05 | Accepted | **`rusqlite` (bundled SQLite) for M0–M3 Storage Engine** — Direct PRAGMA/ZDR control (`secure_delete`, `wal_checkpoint`, `VACUUM`), fast builds; repository traits keep the M4 `sqlx`/PostgreSQL adapter swap clean. |
| ADR-012 | 2026-12-04 | Accepted | **Idempotent Run Rows + Atomic XDG Artifact Store (M1-02)** — `UNIQUE (project_id, idempotency_key)` on a nullable `runs` column (atomic create-or-get; ZDR purge frees the key), PSD §4 result fields never collapse into status, `ArtifactStore` writes temp-file+rename with component/symlink/escape defenses. |

| ADR-013 | 2026-12-04 | Accepted | **Pinned CfT Installer + Process-Group Supervisor (M1-03)** — Google publishes no artifact hashes (verified live over 2683 versions), so `browsers.lock.json` pins the digest computed from a real download of CfT 158.0.8127.107 linux64 (`6cd5523d…53f7`, 208,053,173 bytes); runtime re-verifies every download + cached binary, self-heals corrupt cache; supervisor owns pgid, two-phase TERM→KILL teardown, releases `ProfileLease` only after verified reap. |

| ADR-014 | 2026-12-04 | Accepted | **Authenticated CDP Gateway + Single Screencast Multiplexer (M1-04)** — one loopback-only WS client with monotonic-id correlation + lazy `Target.attachToTarget(flatten)` session routing; deny-by-default scopes (Viewer=`Input.insertText` only, Agent≠screencast trio, System in-process); opaque 128-bit revocable capability tokens (getrandom 0.4.3) that never render in Debug/Serialize + `redact()`; multiplexer subscribes before `startScreencast`, fans out over bounded broadcast (viewer 64/recorder 128) and acks immediately — slow subscriber sees honest `Lagged` while acks keep flowing; every behavior tested over real WS I/O against an in-process mock CDP server. |

*(Append ADR-015+ here as you make autonomous decisions during M0–M4.)*
