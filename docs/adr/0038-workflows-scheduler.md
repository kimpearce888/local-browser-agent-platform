# ADR-038: Versioned Deterministic Workflows, Approval-Gated Execution, and the Cron/Interval/Webhook Scheduler (M3-05)

**Status:** Accepted · **Date:** 2026-12-06 · **Milestone:** M3-05
**Scope:** new pure crate `workflow-engine`; `storage` (migration 10: workflows / workflow_executions / schedules); `api-server` (workflows + schedules routers); extends ADR-037

## Context

PSD §3.5 and the PRD M3 milestone: "versioned deterministic workflows
with AI repair, cron/webhook scheduler". ADR-037 left one honest scope
note open: the approval engine did not yet BLOCK execution. M3-05 is
where the gate becomes mechanical: a workflow step whose policy
decision requires approval physically stops the execution until a
human grants THAT digest.

## Decision

### 1. The plan is fixed before anything runs

`WorkflowDef` is plain data (name, steps with stable ids, kind +
payload). The executor (`WorkflowExecutor`) NEVER consults an LLM: it
validates the definition (all errors, not just the first), then walks
steps deciding each with the SAME `ApprovalPolicy` and the SAME
`action_digest` function as interactive actions. A workflow step and a
hand-typed action are indistinguishable to the security layer — there
is no second, weaker path. `step_digest == action_digest` is tested
directly.

### 2. The approval gate is mechanical

A gated step parks the execution (`status: awaiting_approval`, cursor
at the step, full `ExecutionState` JSON persisted). The execute
endpoint OPENS the pending approval row automatically (digest +
reasons, `action_kind: "workflow_step"`), so the human grants through
the exact M3-04 endpoints. Resume:

- requires the row to be parked (`NotAwaitingApproval` otherwise);
- requires the presented approval to be GRANTED (denied → `not_granted`,
  consumed → `double_submit`);
- requires the grant's digest to equal the parked step's digest
  (mismatch → `digest_mismatch` — a grant for one action can never be
  transplanted onto another);
- consumes the grant ATOMICALLY (one `UPDATE WHERE status='granted'`)
  and continues the walk, persisting the new state.

Every transition appends run events (`WorkflowExecutionStarted /
AwaitingApproval / Resumed / Completed`, plus `ScheduleFired`) — the
run log remains the audit trail.

### 3. Versions are immutable; repair passes a test gate

`(name, version)` is the primary key; creating version n+1 is an
INSERT and nothing in the store ever UPDATEs a `definition_json` — a
schedule or an auditor pointing at version 3 keeps version 3 forever.
Version rows of one logical workflow share the id; the readback is by
`(id, version)` (query_row by id alone would silently return v1 —
caught by a failing test, kept as a doc-comment warning).

AI repair NEVER writes a version. The candidate goes through
`repair_gate`: engine validation + a per-step digest diff vs the base
(added/removed/changed/unchanged, old and new digests shown). The gate
is pure and auditable; unacceptable candidates → 422 with the FULL
error list and no version; no-op candidates are reported (`noop`) and
create nothing; acceptable ones become version n+1. The AI is a
proposer; the gate is deterministic.

### 4. Scheduler: pure math + a deterministic tick

`ScheduleSpec` is `cron | interval | webhook` with `OverlapPolicy`
skip/allow/queue. Cron is a minimal 5-field parser (`*`, `*/n`, ranges,
lists; 0=Sunday), UTC only by construction (DST out of scope). Next
fire is a PURE function of (spec, after) — minute-resolution scan
bounded at 366 days; a never-firing spec returns empty, not a hang
(tested with Feb 31). `GET .../next-fire-times` previews the same
function; `POST /api/v4/scheduler/tick {now}` advances due schedules
with `now` as a REQUEST field — no hidden clock reads, so the tick is
replayable and testable. Overlap: an active execution (running/
awaiting_approval/queued) + `skip` policy advances the cursor and
records the skip; `allow`/`queue` start anyway. Webhooks fire on
opaque capability-token presentation (`whk-…`), 404 on wrong token,
410 when disabled. Cron specs are validated at write time. Schedules
use the STRICT default policy — a schedule never widens the approval
posture.

### 5. Honest scope notes

- `on_failure` (stop/continue) is carried and diffed but not yet
  exercised by real step execution — the browser-run wiring of steps
  lands with M3-06+; today the executor decides WHAT may run and what
  needs approval, which is the auditable plan layer.
- `queue` overlap currently creates the execution row immediately (the
  gate still applies); true worker-claimed queuing is a scheduler-EOF
  concern.
- The tick is invoked by API; a resident background loop is
  intentionally absent (single-process, deterministic testing first).

### 6. Pitfalls (memory)

- The `with_conn` reentrancy deadlock (M3-04) was RE-caught by the
  battery: `ScheduleStore::create` called `Self::get` inside the
  guard; both schedule tests hung 60+ s. Fixed by reading back inside
  the same guard. Rule is now on both memory and doc-comments.
- `next_fire` after a DST-less UTC scan needed `DateTime::
  from_timestamp_millis` (chrono deprecates the naive constructor).
- Test `now` timestamps must be AFTER the schedule's real `created_at`
  wall-clock moment — the tick's cursor starts there, and a past `now`
  silently fires nothing (caught by the tick test asserting fired==1).

## Evidence

- workflow-engine 14 tests: validation reports ALL problems;
  digest-shared-with-interactive binding; gate parks the walk and
  resume refuses wrong digests then advances gate-by-gate to
  completion; state JSON round-trips losslessly; resume on completed
  refused; invalid definitions fail WITHOUT outcomes; repair gate
  noop/changed/added/removed diffs + full error refusal + engine-error
  mapping; cron grammar accept/reject (9 junk cases); exact next-fire
  (strictly-after, dom/month/dow narrowing, year rollover);
  interval/webhook semantics; multi-fire preview; never-fire → empty.
- storage +6 (versions immutable + monotonic per name; invalid never
  persist; execution parks at gate + resume enforces digest; purge
  per run; schedule create validates cron + webhook tokens; monotonic
  mark_fired + enable/delete).
- api-server workflows +3, schedules +3 (execute→gate→fresh approval
  per execution; resume consumes + double-submit; repair 422 no
  version; tick fires due + skip-overlap + disabled silent +
  ScheduleFired trail; webhook token flows; pure preview values).
- Gate: fmt ok; clippy --workspace --all-targets -D warnings = 0;
  cargo test --workspace 368 passed / 0 failed (+25 vs M3-04); pytest
  96 passed; ruff clean; agent_status --strict PASS.

## Alternatives considered

- Storing versions as git objects in the workspace: versioning gets
  diffing for free but couples workflow identity to a filesystem tree
  and breaks the single-SQLite audit story; JSON rows keep ZDR and the
  purge semantics uniform.
- LLM-in-the-loop repair with auto-apply: violates the deterministic
  execution property; the test gate keeps the human AND the validator
  in charge.
- `cron` crate: battle-tested but pulls a parser we only need 20
  lines of, and determinism (and the never-fires-is-empty contract)
  is clearer owned here. Revisit only if DST/second-level specs land.

## References

- `crates/workflow-engine/src/{lib,engine,repair,cron}.rs`
- `crates/storage/src/{workflows,schedules,migrations}.rs` (v10)
- `crates/api-server/src/{workflows,schedules}.rs`
- ADR-037 (approval engine — the gate consumed here), PSD §3.5, PRD M3
