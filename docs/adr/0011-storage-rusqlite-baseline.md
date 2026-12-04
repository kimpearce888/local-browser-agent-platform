# ADR-011: SQLite via `rusqlite` (bundled) for M1–M3; Postgres Adapter Deferred to M4

- **Date:** 2026-12-05
- **Status:** Accepted
- **Milestone / Task:** M0-03 / M0-05 (storage crate baseline)
- **Decider:** Autonomous Agent (verified against LBAP v5.0 invariants)

## Context

PSD §2 assigns `storage` the SQLite WAL engine with migrations and ZDR secure
purge for M1–M3, and a PostgreSQL adapter only in M4. The M0 sandbox exposes 2
CPU cores, and the M0-06 gate rebuilds the workspace on every push. `sqlx` 0.9.1
(verified latest, min rustc 1.94) pulls a large async dependency tree and enforces
compile-time query checking that needs a live database or offline metadata step
in CI for every migration change.

## Research & Evidence

- Verified live: `sqlx 0.9.1` is the current stable line (crates.io,
  2026-12-04); usable with rustc 1.100.1 if adopted later.
- The ZDR requirements in PSD §3.4 (`PRAGMA secure_delete = ON`,
  `wal_checkpoint(TRUNCATE)`, `VACUUM`) are direct SQLite PRAGMA/vacuum
  operations; `rusqlite` exposes all of them synchronously, and SQLite itself
  can be compiled in via the `bundled` feature so no system library is needed in
  CI or on user machines.
- `tokio` async boundary for a synchronous engine is a thin
  `spawn_blocking` wrapper — the storage hot path (event log commits) is
  short-lived.

## Options Considered

1. **Option A: `sqlx` (sqlite) from M0.** (Pros: async-native, one stack through
   M4. Cons: heavier builds, compile-time-checked queries complicate CI
   migrations loop, Postgres features unused until M4.)
2. **Option B: `rusqlite` (bundled SQLite) now; keep a repository trait boundary
   so the M4 Postgres/`sqlx` adapter slots in behind the same trait.** (Pros:
   fast builds, full PRAGMA/ZDR control, zero system deps via `bundled`. Cons:
   async wrapper code; M4 Postgres still needs `sqlx`.)

## Decision

**Option B.** `crates/storage` uses `rusqlite` with `bundled` SQLite, WAL mode,
`secure_delete`, and an embedded-migrations runner from M0 onward. The
`EventStore`/`Storage` traits are defined so M4's PostgreSQL + S3 adapter
(ADR-008) implements the same traits via `sqlx` without rewriting callers.

## Consequences & Verification

- Positive impacts: M0–M3 gate builds stay fast; ZDR primitives are directly
  testable (secure_delete + wal_checkpoint + VACUUM covered by unit tests).
- Trade-offs / risks mitigated: trait boundary documented to prevent callers
  from binding to rusqlite types directly.
- Automated test(s) enforcing this decision: `crates/storage` tests open a temp
  SQLite file, assert WAL + secure_delete PRAGMAs take effect, apply
  migrations twice idempotently, and purge events via the ZDR routine.
