# ADR-012: Idempotent Run Rows + Atomic XDG Artifact Store (M1-02)

- **Date:** 2026-12-04
- **Status:** Accepted
- **Milestone / Task:** M1-02
- **Decider:** Autonomous Agent (verified against LBAP v5.0 invariants)

## Context

PSD §4 mandates two data-integrity mechanisms that did not yet exist in the
storage crate: (1) unique `(project_id, idempotency_key)` on side-effecting
creates (Cloud V4 clients like `browser-use-sdk` retry POST /runs on flaky
links — each retry must return the SAME run, never spawn a duplicate), and
(2) result fields persisted separately from execution status
(`run_status`, `is_done`, `is_successful` nullable, `judgement`,
`final_result`, `structured_output`, `usage`). Additionally the PSD §2 layout
assigns storage an "atomic workspace/artifact/profile FS store" with XDG paths
and traversal/symlink protection.

## Research & Evidence

- PSD §4 (read from the committed spec): "Unique `(project_id, idempotency_key)`
  on side-effecting creates; unique monotonic `(run_id, sequence)` on
  `run_events` committed transactionally with state changes" and the
  never-collapse list of result fields.
- SQLite semantics: `UNIQUE` constraints treat NULLs as distinct, so runs
  without an idempotency key never collide; `INSERT OR IGNORE` +
  `conn.changes()` inside the single-connection mutex gives atomic
  create-or-get without a `BEGIN`/`COMMIT` race (verified in
  `crates/storage/src/runs.rs` tests: same key → same row id, `created=false`;
  different key → new row; different project + same key → two rows).
- POSIX `rename(2)` within one filesystem is atomic for readers, so
  temp-file-in-same-dir + rename is the standard artifact-write pattern.

## Options Considered

1. **Option A: Idempotency via a separate `idempotency_keys` lookup table.**
   (Pros: keys could outlive rows. Cons: two writes per create, purge
   complexity, drift risk; LBAP purges runs ZDR-style including keys, so
   key lifetime == run lifetime.)
2. **Option B: `UNIQUE (project_id, idempotency_key)` directly on `runs`
   (nullable key), `INSERT OR IGNORE` + fetch-back.** (Pros: one write,
   purge removes key with the row automatically, constraint enforced by the
   engine even under foreign callers. Cons: NULL-key runs never dedupe —
   which is exactly the required semantics: only side-effecting creates
   carry keys.)
3. **Option C: Artifact store via direct `fs::write`.** (Pros: simpler.
   Cons: torn reads under concurrent download/screenshot writes; no
   traversal defense.)

## Decision

**Options B + temp-file-rename.** Migration 0002 adds the `runs` table with
`UNIQUE (project_id, idempotency_key)` (nullable) and all PSD §4 result
columns; `RunStore::create` is atomic create-or-get; `transition` enforces the
core-domain run graph and derives `is_done` from terminality only — result
fields NEVER flip `run_status`. `ArtifactStore` writes under
`LBAP_DATA_DIR` → `$XDG_DATA_HOME/lbap` → `~/.local/share/lbap`, validating
every path component (no empty/`.`/`..`/`/`/`\`/NUL), refusing symlinked
components, verifying the canonical path stays inside the store root, and
committing writes via same-directory temp file + `rename(2)`. ZDR purge
(`RunStore::zdr_purge`, `ArtifactStore::purge_run_artifacts`) removes runs,
their events, and their artifact trees together.

## Consequences & Verification

- Positive impacts: retried Cloud V4-style creates are safe; judge/usage/
  structured-output can be written post-run without lying about status;
  artifact writes are crash-atomic and cannot escape or follow planted
  symlinks (regression-tested).
- Trade-offs / risks mitigated: sessions table is not yet built —
  `runs.session_id` is an opaque UUIDv7 reference until the supervisor lands
  (M1-05) and will gain a FK then; documented here so nobody assumes
  referential enforcement today.
- Automated test(s) enforcing this decision: 9 `runs` tests (idempotent
  create/retry, per-project key scoping, graph-checked transitions incl.
  interrupted-vs-recovery, independent result fields, setters fail on unknown
  run, ZDR purge frees the key, serde roundtrip) and 8 `artifacts` tests
  (roundtrip/list, atomic overwrite with no temp litter, traversal &
  component rejection, symlink refusal, purge, workspace namespacing, XDG
  priority) — all green under `cargo test --workspace` (75 total).
