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

*(Append ADR-009+ here as you make autonomous decisions during M0–M4.)*
