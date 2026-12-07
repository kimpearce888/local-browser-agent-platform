# ADR-037: Action-Digest Approval Engine + Verified ZDR (M3-04)

**Status:** Accepted · **Date:** 2026-12-06 · **Milestone:** M3-04
**Scope:** `policy-security` (approvals engine), `storage` (approvals store + zdr module + migration 9), `api-server` (approval + ZDR endpoints); extends ADR-035/036

## Context

PSD §3.4 line 46: "Approval Engine (action-digest bound, double-submit
prevention)". PRD FR-20: "action-digest Approval Engine, canary
redaction, and verified ZDR mode (`PRAGMA secure_delete = ON`,
`wal_checkpoint(TRUNCATE)`, `VACUUM`, plus local-LLM-log disclosure)".
An agent run can perform consequential actions (payments, form
submits, navigation); the approval layer must guarantee that a human
grants ONE EXACT ACTION — not a vague intent that can be re-pointed at
a different amount, merchant, or host between grant and execution.

## Decision

### 1. The digest IS the binding

An approval is granted for a SHA-256 digest of the canonical form of
the action (kind + payload), never for a run id or a flag:

- **Canonical form**: JSON with recursively sorted object keys and no
  insignificant whitespace. Semantically equal payloads hash equal
  regardless of key order (tested); arrays keep order (semantic).
  Money is documented as integer `amount_cents` to avoid float drift.
- **Kind is inside the envelope** (`{"kind": ..., "payload": ...}`) —
  swapping navigate↔payment invalidates the grant like any other
  mutation.
- **Consume re-digests server-side** from the payload the run submits
  at execution time. Mutating amount (19999→999 cents), merchant,
  URL, or kind all fail with `digest_mismatch` (tested end-to-end
  through the HTTP handlers), and the row stays `granted` — the
  tamper attempt consumed nothing but left a refusal event on the
  audit trail.

### 2. Double-submit prevention is a one-way state machine, enforced atomically

`pending → granted → consumed` (or `pending → denied`, terminal):

- `decide` moves only pending rows (`UPDATE ... WHERE status='pending'`);
  a denial cannot be re-granted, a consumed row cannot be re-granted.
- `consume` is a single `UPDATE ... WHERE id=? AND status='granted'`
  whose rows-affected count decides success. Two concurrent consumers
  of one grant cannot both win (exactly one row changes). Replay after
  consumption loses (tested).
- The pure engine (`verify_consume`) runs BEFORE the write and names
  the refusal (`digest_mismatch` / `double_submit` / `denied` /
  `not_granted`) so the HTTP surface can be precise; the atomic UPDATE
  remains the last line even if the pure check raced.

### 3. Deterministic policy, fail closed

`ApprovalPolicy::decide` returns `Auto` or `RequiresApproval{reasons}`:

- Payments: `amount_cents >= max_auto_payment_cents` requires approval;
  a MISSING amount requires approval (no threshold configured ⇒ every
  payment requires approval — the PSD default posture).
- Navigate/form-submit/download: the target host (extracted from the
  payload URL, http(s)-only, userinfo-stripped) must be on the allow
  list; the match is dot-anchored suffix (`acme.example` allows
  `app.acme.example`, refuses `evilacme.example`,
  `acme.example.evil.tld`, and `https://acme.example@evil.example/`).
  No parseable URL ⇒ approval required. `always_require` kinds fire
  even on allowed domains.
- Every auto decision is STILL persisted (status `auto`) with its
  digest, so the audit trail covers what ran without a human too.

### 4. The run event log is the audit trail

Four new `EventKind`s (`RunApprovalRequested/Granted/Denied/Consumed`)
append to the durable run log on every transition — including refused
consumes, which carry the refusal kind and the submitted digest. The
tamper test asserts the trail contains the `digest_mismatch` refusal.

### 5. ZDR: measured facts, not vibes

`storage::zdr::maintenance` runs `PRAGMA wal_checkpoint(TRUNCATE)` →
`VACUUM` → final checkpoint (VACUUM itself writes WAL pages), then
reports EVIDENCE: checkpoint busy flag, WAL bytes-after (must be 0),
freelist-count-after (must be 0 — VACUUM empties it), temp files
removed. `secure_delete=ON` was already enforced and probed at engine
open (M0); this pass closes the two gaps it cannot (WAL images, free
pages). Temp cleanup removes only root-level `*.tmp`/`*.part` files —
no recursion into workspaces (tested). In-memory DBs report 0 WAL
bytes honestly.

**Local-LLM-log disclosure (FR-20)**: the report carries required
disclosures — local inference servers (LM Studio/Ollama) retain their
own request logs OUTSIDE LBAP's control, and OS page cache/filesystem
journal copies decay outside SQLite's reach. Saying this is part of
ZDR, not a disclaimer.

`GET /api/v1/zdr/status` (PRAGMAs, page/freelist, WAL bytes,
disclosures) and `POST /api/v1/zdr/maintenance` (the evidence-bearing
report) expose it.

### 6. Pitfall caught by the battery: non-reentrant DB mutex

The first `ApprovalStore::create` called `Self::get` INSIDE the
`with_conn` guard — `Db`'s connection `Mutex` is non-reentrant, so
every test deadlocked (two CI-style runs hung 37 and 26 minutes; the
hung test binaries were the diagnostic). Fixed by reading the row back
inside the same guard; recorded in memory. Rule: never call another
`Db` method from inside a `with_conn` closure.

### 7. Honest scope notes

- Policy thresholds come from config + an env override
  (`LBAP_MAX_AUTO_PAYMENT_CENTS`); there is no per-session policy
  object yet — widening the allow list is an M3-06/M3-07 concern.
- Approvals do not yet BLOCK execution mechanically (the run loop does
  not gate on pending approvals); M3-05 workflows wire the gate into
  the step scheduler. The engine, state machine, and wire contract are
  complete and tested; enforcement point lands with workflows.

## Evidence

- policy-security approvals: 5 tests (canonical order-insensitivity +
  array order semantics; digest sensitivity to amount/merchant/URL/
  kind swaps and key-order stability; fail-closed payment thresholds;
  suffix-anchored domain list incl. userinfo trick; consume
  verification incl. replay/denied/pending).
- storage approvals: 3 tests (lifecycle + double-submit atomicity,
  terminal denial, purge-for-run ZDR semantics); zdr: 2 tests
  (measurable maintenance report incl. WAL 0 bytes and freelist 0, in-
  memory honesty) + 1 temp-cleanup test; storage total 62.
- api-server approvals: 2 tests (grant→tamper-refuse→consume→replay
  refuse end-to-end through handlers with event-trail assertions;
  auto-decision recording); zdr status/maintenance module + temp test;
  api total 16.
- Gate: fmt ok; clippy --workspace --all-targets -D warnings = 0;
  cargo test --workspace 343 passed / 0 failed (+13 vs M3-03b);
  pytest 96 passed; ruff clean; agent_status --strict PASS.

## Alternatives considered

- Digest over the raw request JSON string: key order would invalidate
  semantically equal grants — canonical form is the fix.
- Signing approvals with the vault key instead of digests: adds key
  management and secrecy where INTEGRITY is the only requirement;
  SHA-256 over canonical form is sufficient and verifiable offline.
- Blocking inside the engine on expiry timestamps: expiry needs a
  clock source the pure layer doesn't have; expiry is enforced at the
  storage/API layer when workflows consume approvals (M3-05).

## References

- `crates/policy-security/src/approvals.rs`
- `crates/storage/src/approvals.rs`, `crates/storage/src/zdr.rs`, `crates/storage/src/migrations.rs` (v9)
- `crates/api-server/src/approvals.rs`, `crates/api-server/src/zdr.rs`
- ADR-035 (vault), ADR-036 (fill broker), PSD §3.4, PRD FR-20
