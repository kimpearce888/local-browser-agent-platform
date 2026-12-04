# ADR-010: Rust Workspace Crate & Version Baseline (M0)

- **Date:** 2026-12-05
- **Status:** Accepted
- **Milestone / Task:** M0-03 / M0-05
- **Decider:** Autonomous Agent (verified against LBAP v5.0 invariants)

## Context

PSD v5.0 fixes the 8-crate workspace layout but leaves exact crate versions to
M0 research. The sandbox toolchain (Rust 1.100.1, 2 CPU cores) constrains compile
time, and M0-06 requires `cargo check`, `cargo clippy -D warnings`, and
`cargo test --workspace` to pass for every push (mirrored by CI).

## Research & Evidence

Live crates.io API queries (2026-12-04) — latest stable versions and their
declared minimum Rust:

| Crate | Latest stable | min rustc |
|---|---|---|
| axum | 0.8.9 | 1.80 |
| tokio | 1.54.1 | 1.85 |
| sqlx | 0.9.1 | 1.94.0 |
| rmcp | 3.12.1 | 1.88 |
| reqwest | 0.13.5 | 1.85.0 |
| serde / serde_json | 1.0.229 / 1.0.154 | 1.56 / 1.71 |
| tracing / tracing-subscriber | 0.1.44 / 0.3.23 | 1.65 |
| uuid (v7 feature) | 1.29.3 | 1.89 |
| thiserror | 2.0.21 | 1.77 |
| clap | 4.6.10 | 1.85 |
| tower-http | 0.7.1 | 1.65 |
| tokio-tungstenite | 0.30.0 | 1.85 |
| chrono | 0.4.45 | 1.62 |

All are compatible with the installed stable toolchain (rustc 1.100.1). `rmcp
3.12.1` supersedes the pre-seeded note's `>=3.8.0` assumption and satisfies the
`2026-07-28` stateless-core + `2025-11-25` legacy dual-era requirement planned
for M2-08.

## Options Considered

1. **Option A: Wire every dependency (axum, sqlx, rmcp, reqwest, tungstenite,
   argon2, keyring…) into all crates now.** (Pros: no later dependency edits.
   Cons: multi-minute full-workspace builds on 2 cores on every M0 iteration;
   unused deps in M0 crates.)
2. **Option B: Per-crate minimal deps for M0 skeleton, centralized in
   `[workspace.dependencies]`, adding rmcp/reqwest/tungstenite in the milestone
   that uses them (M2).** (Pros: fast, warning-clean clippy builds; each dep is
   used where declared. Cons: small Cargo.toml churn per milestone.)

## Decision

**Option B.** M0 wiring: `core-domain` (serde, uuid v7, thiserror, chrono),
`storage` (rusqlite bundled — see ADR-011), `browser-runtime` (walkdir-free std
implementation), `agent-runtime` (serde_json), `policy-security` (std only),
`api-server` (axum, tokio, tower-http, tracing), `mcp-cli` (clap). `Cargo.lock`
is committed for reproducible CI. Version facts for sqlx/rmcp/reqwest/
tokio-tungstenite are recorded here and in `RESEARCH_NOTES.md` for M2 adoption.

## Consequences & Verification

- Positive impacts: `cargo clippy --workspace --all-targets -- -D warnings` and
  `cargo test --workspace` stay fast enough for per-push iteration in the
  sandbox and in GitHub Actions.
- Trade-offs / risks mitigated: no speculative deps rotting unused; M2 upgrade
  risk bounded by recorded verified versions.
- Automated test(s) enforcing this decision: the M0 gate itself —
  `cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D
  warnings && cargo test --workspace` must exit 0.
