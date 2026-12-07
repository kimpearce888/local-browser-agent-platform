# ADR-039: Multi-Agent Team Orchestration — Verified DAGs, Unique Browser Bindings, and the Handoff Ledger (M3-06)

**Status:** Accepted · **Date:** 2026-12-07 · **Milestone:** M3-06
**Scope:** new pure crate `teams`; `storage` (migration 11: teams / team_tasks / team_artifacts); `api-server` (teams router); integrates the M1-07 GPU/VRAM Slot Scheduler; extends ADR-037/038 posture

## Context

PSD §3.6 and the PRD M3 milestone: "multi-agent team orchestration —
DAG dependencies, independent named agents with unique Browsers,
shared workspace artifact handoff, integrated with GPU/VRAM Slot
Scheduler." M3-08's acceptance gate then demands a concurrent
4-agent isolation + VRAM scheduling test, so the concurrency
structure landed here must make that test mechanical, not heroic.

## Decision

### 1. The DAG is verified before anything exists

`TeamSpec` = named agents (provider/model = slot-scheduler candidates)
+ named tasks + explicit dependencies and artifact contracts.
`validate()` rejects — reporting ALL problems, never just the first:
duplicate agent names, duplicate task ids, unknown agent/task
references, self-dependencies, cycles (Kahn), consumes with no
producer, two producers for one artifact, and consumers whose producer
is outside their transitive dependency closure. The storage layer
re-validates at insert (belt-and-suspenders) and the API validates
BEFORE insert so the full list reaches the author as 422, not the
store's 500. No LLM anywhere in planning.

### 2. Waves are the concurrency structure

`execution_waves` topologically levels the DAG; every task in a wave
may run concurrently. Tasks with no dependencies are ready
immediately (vacuously satisfied — caught by a test that initially
asserted the opposite). A cyclic spec yields an EMPTY wave plan, not
a wrong partial order or a hang.

### 3. Agents are named and browsers are unique

`TeamSlotPlan` binds agent at sorted position i to browser slot i —
unique, contiguous, deterministic across serializations. Two agents
never share a browser binding; the same agent keeps the SAME binding
in every wave it appears. The plan also lists per-wave (provider,
model) candidates — the exact input contract for
`SlotScheduler::acquire_among`.

### 4. GPU/VRAM integration is real, not notional

The api-server test drives the REAL M1-07 SlotScheduler against a
4-agent wave-0 plan (the M3-08 shape): a1 (lm_studio) and a3 (ollama)
admit immediately — distinct (provider, model) slots; a2, wanting the
SAME lm_studio slot, BLOCKS while a1 holds the single permit
(asserted by polling `is_finished`); dropping a1's permit (RAII)
admits a2. The plan tells the runner to queue, never to over-admit
VRAM. `max_concurrent_turns: 1` matches how local LLM servers actually
serve turns.

### 5. Artifact handoff is a ledger, not a hope

`ArtifactLedger` (pure, serializable): produce requires the task
RUNNING, the artifact declared in `produces`, and not already
produced (TaskClosed takes precedence over NotRunning); consume
requires the artifact produced, the consume declared, and ALL direct
dependencies completed — every refusal is a typed error
(`NotProducedYet` vs `ConsumeNotDeclared` are distinct). Each consume
appends a `HandoffRecord` (artifact, producer agent → consumer agent,
sha256, optional workspace_file_id) so the shared workspace carries
provenance end to end. `TeamArtifactStore` mirrors the ledger as
`produced` + `handoff` rows; `TeamTaskStore::advance` flips pending →
ready when direct dependencies complete.

### 6. Wire and events

`POST /api/v4/teams` (create + plan), `GET .../{id}` (spec + plan +
rows), `POST .../execute {runId}` (instantiate rows, flip wave 0, one
run scope per team — re-execute is 409), `POST .../tasks/{id}/start |
complete {artifacts:[{artifact, sha256, workspace_file_id}]} | fail
{reason}`, `GET .../handoffs`. EventKind +4 (`TeamExecutionStarted`,
`TeamTaskCompleted`, `TeamTaskFailed`, `TeamHandoffRecorded`) — the
run log remains the audit trail.

### 7. Honest scope notes

- Task execution itself is declarative here: rows move
  pending→ready→running→completed/failed and the ledger verifies the
  handoff CONTRACT; the LLM/browser turn that produces an artifact
  arrives with the runner wiring (M3-07+). What exists now is the
  auditable orchestration layer — graph, waves, slots, provenance.
- `TeamHandoffRecorded` is emitted by produce/consume persistence
  paths; the API currently records produced rows on complete; handoff
  rows flow through `TeamArtifactStore::record_handoff` (tested at the
  storage layer).
- The team executes once per run scope; repeated execute is a 409, not
  a silent second team.

### 8. Pitfalls (memory)

- The `with_conn` non-reentrant rule held this time (no hangs) — the
  doc-comments from M3-05 carried the lesson.
- `ProduceInput`'s wire shape is snake_case (`workspace_file_id`); a
  test initially sent camelCase and got a NULL provenance column —
  serde attrs and test payloads now agree.
- Real `SlotScheduler` API: `acquire_among(&candidates, &loaded_ids)
  -> SlotPermit` (blocking, not Result), `ModelCandidate { provider,
  model_id }` — the integration test was written against the actual
  signatures, not assumed ones.
- `execution_waves` must return empty (not debug_assert) on an
  incomplete topological sort — the "cyclic never waves" contract.

## Evidence

- teams 13 tests: full-error validation (9 distinct problems in one
  spec), topological waves (chain + diamond), artifact closure +
  single-producer, cyclic → no waves, spec round-trip, produce/consume
  state machine (running-gate, declaration gate, completion gate,
  cross-agent handoff with provenance, double-produce, closed-task,
  distinct refusals, lossless JSON), unique contiguous bindings,
  per-wave agents, invalid-spec plan refusal.
- storage +3 (invalid never persists; waves instantiate; advance
  flips only dependency-satisfied; produce/handoff provenance rows;
  purge), api +3 (execute→complete→advance→handoffs with events +
  409 re-execute; 422 full error list with nothing persisted; REAL
  SlotScheduler admission/block/RAII-release).
- Gate: fmt ok; clippy --workspace --all-targets -D warnings = 0;
  cargo test --workspace 387 passed / 0 failed (+19 vs M3-05); pytest
  96 passed; ruff clean; agent_status --strict PASS.

## Alternatives considered

- Embedding teams in workflow-engine: workflows are versioned
  deterministic plans; teams are named concurrent agents with
  handoffs — different state machines, and the workspace handoff
  ledger would pollute the workflow versioning story. Separate pure
  crate, shared ethos (validate-everything, deterministic, no LLM).
- Bash-style string references between agents: no machine-checkable
  contract; the artifact ledger makes every dependency an asserted
  fact with a hash.
- Holding slot permits inside the orchestrator: permits must span the
  actual LLM turn (runner), not the planning call; the plan/candidate
  split keeps RAII ownership honest.

## References

- `crates/teams/src/{lib,spec,handoff,slots}.rs`
- `crates/storage/src/teams.rs` (migration v11)
- `crates/api-server/src/teams.rs` (incl. SlotScheduler integration test)
- ADR-037 (approval posture — schedules and teams inherit the strict
  default policy), ADR-038 (deterministic workflows), PSD §3.2/§3.6,
  PRD M3
