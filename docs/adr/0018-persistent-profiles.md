# ADR-018: Persistent Chromium Profiles — Clone-on-Use Snapshots, CAS
# Commit, age-Encrypted Export, and the Path-Free Worker Channel (M1-08)

- **Date:** 2026-12-05
- **Status:** Accepted
- **Milestone / Task:** M1-08
- **Decider:** Autonomous Agent

## Context

TODO M1-08: create, clone-on-use, versioned snapshots stripping Chromium
caches, conflict-safe CAS commit, encrypted export/import, and an
explicit local Chrome copy warning. Constraints found in the codebase
and specs: migration 1's doc-comment CLAIMED a profiles table but its
SQL never created one (the "schema seam" was an overstatement — fixed
here by migration 3); `ChromiumSupervisor` already derives per-profile
`user_data_dir` paths and launches Chromium with `--user-data-dir` (M1-02);
PSD §4 forbids exposing Chromium profile directories to the Python
worker; browser-use 1.0.x removed `BrowserProfile` (options now go
straight into `Browser(...)` kwargs — verified against the pinned
source); the workspace already carries `zip` 9.9 (deflate) but no
crypto crate.

## Options Considered

1. **Store snapshots inside the SQLite DB (blobs).** Rejected: Chromium
   user-data trees are large and directory-shaped; SQLite rows would
   bloat WAL and fight the artifact-store design already in storage.
   Files live in the profile FS store; rows are the registry of record.
2. **Mutable live profile dirs (Chromium writes straight into the
   canonical snapshot).** Rejected: crashes mid-run would corrupt the
   canonical state and two sessions sharing a profile would race.
   Clone-on-use gives every session a private working copy; canonical
   snapshots change only through committed CAS transitions.
3. **CAS via file locks.** Rejected: flock semantics across process
   restarts and containers are unreliable; the DB row is the single
   serialization point. The commit is two-phase — disk rename first, DB
   CAS second, automatic disk rollback when the CAS loses — so a losing
   writer leaves the session's working copy intact and retryable.
4. **Export encryption: AES-GCM hand-rolled over zip.** Rejected:
   hand-rolled crypto around key derivation is exactly where local tools
   fail audits. `age` (0.11, passphrase/scrypt mode, armored ASCII) is
   a vetted, format-stable choice whose threat model fits "operator
   moves an archive to cold storage".
5. **Worker passthrough of `user_data_dir`.** Rejected outright — PSD §4
   law. The worker receives ONLY allowlisted, path-free `Browser` kwargs
   (`allowed_domains`, `prohibited_domains`, `block_ip_addresses`) via
   `LBAP_SESSION_BROWSER_JSON`; forbidden keys (paths, executables,
   `cdp_url`, `kind`, `use_cloud`) are loud startup errors, not silent
   drops. `keep_alive` is deliberately excluded from the channel — it
   already has its own env knob, and a duplicate would collide at
   `Browser(...)` construction (caught by a real test before this ADR).

## Decision

- **Registry (storage migration 3):** `profiles` (id, name,
  current_version, chrome_kind, last_used_at, timestamps) +
  `profile_sessions` (unique `(profile_id, session_id)`, re-link
  refreshes version+timestamp). `ProfileStore` CRUD + CAS
  `commit_version(expected → next)` with a `cas conflict` error carrying
  the live version.
- **ProfileManager (browser-runtime):** FS layout
  `<root>/profiles/<id>/snapshots/v<N>/` (immutable canonical) and
  `<root>/working/<id>/<session>/` (per-session clone).
  - `create` → row + tree; version 0 = never used.
  - `clone_on_use` → copy current snapshot (or empty tree at v0) to the
    session's working dir, refuses to clobber an existing copy, records
    the linkage, stamps `last_used_at`.
  - `commit` → `strip_profile_caches` (M0 hygiene, PITFALLS #8) on the
    working copy → atomic rename to `v<expected+1>` → DB CAS; on CAS
    loss the rename rolls back and the conflict surfaces with the
    session's copy intact. Symlinks/specials never enter snapshots.
  - `delete` → refuses while any working copy is live, then purges tree
    + rows (ZDR-style cleanup).
  - `export/import` → zip (deflate) with a `lbap_profile.json` manifest
    (format version, name, chrome_kind, snapshot version), age-encrypted
    with a passphrase, ASCII-armored; import refuses missing manifests
    and zip-slip entries (absolute paths, `..`, backslashes) before any
    write, restores content as a NEW profile at v1.
  - `ChromeKind::LocalChrome` surfaces `LOCAL_CHROME_WARNING` on every
    get/list record — the explicit warning is data, not prose.
- **Worker channel (Python):** `browser_options.py` parses/validates the
  allowlist; `RunnerConfig.browser_options` flows into
  `Browser(cdp_url, keep_alive, **options)`; `serve_once` exits 2 with a
  typed reason on violation.

## Consequences & Verification

- Positive: sessions can never corrupt each other's profile state;
  commits are replayable and conflict-safe by construction; export is
  portable and encrypted with vetted crypto; the local-Chrome caveat is
  impossible to omit from any UI/API surface built on `ProfileRecord`.
- Trade-offs: clone-on-use costs a directory copy per session (Chromium
  caches make copies large — the strip happens at commit, copies are
  whole); zip+age means import needs the full archive in memory
  (acceptable for profile-scale archives); age passphrase mode has no
  recovery — the operator owns the passphrase.
- Automated verification: **Rust 153 tests exit 0** (11 new: storage 5 —
  CRUD roundtrip, CAS conflict wording, linkage UPSERT semantics, delete
  cascade, migration-3 presence; manager 6 — explicit warning surface,
  clone-on-use + linkage + duplicate refusal, cache strip + CAS-loss
  disk rollback, live-copy delete refusal + purge, encrypted roundtrip
  with wrong-passphrase honesty and armor check, zip-slip +
  manifest-less refusal); clippy `-D warnings` + `cargo fmt --check`
  clean; **Python 83 tests exit 0** (7 new: allowlist parse, forbidden
  path keys → loud typed errors, unknown keys/shapes, single-channel
  `keep_alive`, real option flow into `Browser` kwargs); ruff clean;
  UI typecheck/lint/tests/build green; `agent_status --strict` PASS.
