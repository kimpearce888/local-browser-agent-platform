# ADR-040: Real Step Execution — on_failure Semantics, Executed Resumes, and the Team Tick (M3-07)

**Status:** Accepted · **Date:** 2026-12-07 · **Milestone:** M3-07
**Scope:** `workflow-engine` (new `execute` module + `def()` accessor + `pub(crate)` fields); `agent-runtime` (`try_acquire_among`); `teams` (`runner` module); `api-server` (runner injection on `ControlPlaneState`, executed execute/resume paths, next-gate auto-open, teams `/tick`); `storage` (`save_state`); EventKind +2

## Context

M3-05 (ADR-038) delivered the DECISION layer: workflows are validated,
approval-gated, and parked at gates — but the honest-scope note said
`on_failure` was "carried + diffed, not yet exercised," and M3-06's
team orchestration verified the DAG contract without anything that
RUNS a task turn. M3-07 closes both gaps: decided steps actually
execute, and team ticks actually admit agents onto VRAM slots and run
their turns.

## Decision

### 1. Approval grants the right to ATTEMPT, not a guarantee of success

`WorkflowExecutor::execute(runner)` walks from zero and hands every
auto-decided step to a `StepRunner`; `resume_executed(state, digest,
runner)` runs the APPROVED step itself, then the rest. Outcomes carry
`via`: `auto-executed` / `approved-executed` / `failed`. The digest on
a failed outcome is STILL the grant-bound digest — the approval ledger
records that the human authorized exactly this step, whatever the
turn's result.

### 2. on_failure is now real semantics

`stop` (default) halts at the failing step: status `Failed{errors:
[one entry]}`, the runner's message preserved VERBATIM, cursor pinned
to the failed step — later steps never appear in outcomes.
`continue` records the failed outcome and walks to completion. A
cyclic/decided-only distinction is kept honest: `execute()` is a FRESH
walk (start() decides but never executes, so its cursor/outcomes must
not be trusted) while `resume_executed()` trusts the parked cursor
because it IS the gate. Approval gates park exactly as in M3-05 —
execution never bypasses the policy engine.

### 3. The engine stays pure; runners are injected

`StepRunner` (workflow-engine) and `TaskRunner` (teams) are traits;
tests inject deterministic scripted runners. The server wires honest
defaults — `UnavailableRunner` / `UnavailableTaskRunner` report WHY
they cannot run ("host worker not configured in this process") and the
on_failure machinery treats that as a real failure. `ControlPlaneState`
gains `step_runner` / `task_runner` / a lazily-initialized shared
`slot_scheduler` (`Arc<OnceLock<_>>` so every constructor site can
default it). The real host-worker runner is the M3-08+ integration;
what ships now is the auditable execution layer with real failure
paths.

### 4. Executed resumes: the API contract

`POST /api/v4/workflows/{id}/execute {"executeSteps": true}` runs the
walk and persists via the new `WorkflowExecutionStore::save_state`;
`POST /api/v4/executions/{id}/resume {"executeSteps": true}` runs the
approved step and continues. Digest checks and error mappings are
IDENTICAL to M3-05 (grant binds digest, not success). Both endpoints
default to the M3-05 decision-only walk when the flag is absent.

### 5. Resume now opens the NEXT gate (an M3-05 gap fixed)

A resumed walk that parks at a new step auto-opens that step's pending
approval row (action_kind `workflow_step`, digest + reasons) and
returns `approvalId` — a multi-gate workflow is drivable end to end
without re-executing. The consume gate stays the double-submit guard:
after completion a replayed resume is refused (`double_submit` — the
grant was spent).

### 6. The team tick: defer, never block; fail, never lie

`POST /api/v4/teams/{id}/tick {runId}` walks READY tasks in wave
order. Admission is `SlotScheduler::try_acquire_among` — the NEW
non-blocking twin of `acquire_among` (loaded-first, first free slot
wins, saturated → None). No slot → the outcome is DEFERRED (task stays
ready; a later tick retries; never counted as failure) and the request
thread never queues. A slot plus a successful turn records the
declared artifacts through the ledger (undeclared produces are a
contract violation — the task fails with the ledger's verbatim
refusal), completes the task, advances dependents, and emits
`TeamTaskCompleted` + `TeamHandoffRecorded`; a failed turn records the
runner's verbatim reason and `TeamTaskFailed`. A task's permit lives
only across its own turn (RAII drop before the next task).

### 7. Honest scope notes

- The consume side of handoffs is enforced by the ledger and tested at
  the pure/storage layers; the tick records PRODUCED rows (provenance
  with sha256). Runner-declared consumption lands with the real
  browser turn wiring.
- The tick admits ONE task turn at a time per call — wave-level
  concurrency (all wave agents at once) needs the resident supervisor
  loop (M3-08 evidence).
- `execute()` walking from zero re-runs auto steps already decided in
  a prior decision-only walk; callers use either the decision walk or
  the executed walk per execution, not both interleaved.

### 8. Pitfalls (memory)

- Strict default policy: EVERY navigation requires approval
  (`allow_domains` empty). Engine tests needed a policy with test
  hosts allowed; API tests must grant a row PER GATE — a two-gate
  workflow needs two grants and two executed resumes. The earlier
  "one resume completes it" assertions were wrong, not the engine.
- `execution_waves`/`start()` have cursor semantics: `execute()` MUST
  walk from zero (a decision-only start cursor points past executed
  work that never happened). Caught by tests that flip-flopped until
  the contract was made explicit.
- `teams` the CRATE is shadowed by `teams` the MODULE inside
  api-server — extern paths need `::teams::` (same trap as any
  same-named module; M3-06's api module created it).
- `SlotScheduler` saturation is per (provider, model) KEY, not per
  provider — the try-among defer test initially asserted provider-wide
  saturation. Holding a permit in a test must go through the STATE's
  shared scheduler (get_or_init), not a fresh instance.
- `#[tokio::test]` + `#[test]` attribute stacking when inserting
  tests before an existing `#[test]` fn — keep both attributes paired
  with their own fn.

## Evidence

- workflow-engine +9: stop-halts (verbatim error, pinned cursor, later
  steps never ran), continue-walks, digests preserved, gates park with
  a runner, approved step executes once, approved-step failure
  respects on_failure, wrong digest refused + step never ran,
  non-awaiting refused, determinism.
- agent-runtime +1: try_acquire_among never blocks (timeout-wrapped
  None), loaded-first, RAII readmit.
- teams +2: report partitions, scripted runner verbatim errors.
- storage: save_state (+tests via api path).
- api +4: executed stop (verbatim error persisted + WorkflowExecutionFailed
  event, two-gate two-grant flow), executed success (both approved
  steps executed once, double-submit refused), tick completes DAG
  across ticks with ledger provenance + events, tick defers on
  saturated slot (runner never fired) then fails verbatim.
- Gate: fmt ok; clippy --workspace --all-targets -D warnings = 0;
  cargo test --workspace 403 passed / 0 failed (+16 vs M3-06); pytest
  96 passed; ruff clean; agent_status --strict PASS; teams manifest
  warning fixed (serde_json → dev-dependencies).

## Alternatives considered

- Making `execute()` take the parked state: wrong — decision-only
  cursors are not execution cursors; a fresh executed walk is the only
  honest semantics.
- Blocking admission in the tick (`acquire_among`): an HTTP request
  must never queue on VRAM; `try_acquire_among` + DEFERRED keeps the
  control plane responsive and the semantics retryable.
- Silent artifact invention on runner success: the ledger refuses
  undeclared produces — the DAG contract stays machine-checked at
  runtime, not just at write time.

## References

- `crates/workflow-engine/src/execute.rs`, `engine.rs` (`def()`,
  `pub(crate)` fields)
- `crates/agent-runtime/src/slot_scheduler.rs` (`try_acquire_among`)
- `crates/teams/src/runner.rs`
- `crates/storage/src/workflows.rs` (`save_state`)
- `crates/api-server/src/{workflows,teams,queries,lib}.rs`
- ADR-038 (decision layer), ADR-039 (teams), ADR-017 (slot scheduler),
  PSD §3.5/§3.6, PRD M3
