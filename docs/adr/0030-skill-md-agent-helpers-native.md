# ADR-030: Browser Use SKILL.md + agent_helpers.py Native Compatibility (M2-09)

**Status:** Accepted · **Date:** 2026-12-06 · **Milestone:** M2-09
**Complements:** ADR-022 (durable layer), ADR-025 (honesty rule), ADR-027/028/029 (local-only extension patterns)

## Context

The TODO requires "SKILL.md and agent_helpers.py native compatibility so
Browser Use skills work seamlessly locally". Verified facts: the vendored
Cloud V4 document declares zero skill surface, the browser-use OSS repo
ships its own skills under `skills/<name>/SKILL.md` with helpers at
`agent-workspace/agent_helpers.py`, and browser-use 1.0.9 exposes exactly
two injection points — `Tools.action(description)` (a decorator that
registers a callable with its docstring + signature-derived schema) and
`Agent(extend_system_message: str | None)` (no `instructions` param). The
worker receives run configuration from supervisor-provided environment
variables (`LBAP_RUN_TASK`, `LBAP_CDP_URL`, …); there is no per-run
dispatch channel, and YAML is NOT available in the locked worker venv.

## Decision

### 1. The file layout IS the registry

`<data_root>/skills/<name>/SKILL.md` (required) plus optional
`agent_helpers.py` — the same convention browser-use uses. The FILES are
the source of truth; the worker reads them directly via
`LBAP_SKILLS_DIR` + `LBAP_SKILLS` (comma-separated names, exactly like
the other supervisor env). No DB mirror, no dual-write drift: the v1 API
lists the directory, so what the API reports is what the worker loads.

### 2. Loading a skill does two REAL things

- SKILL.md body (after the frontmatter) → appended as
  `extend_system_message` sections (`## Skill: <name>`), so the agent
  actually reads the instructions through browser-use's own extension point.
- Every PUBLIC top-level callable in `agent_helpers.py` → registered via
  `Tools.action(docstring)` into the runner's Tools registry BEFORE the
  Agent is constructed (the registry is what the Agent snapshots), so
  the model can genuinely CALL the helper mid-run. Private names and
  non-functions are skipped.

The frontmatter parser handles the subset the OSS files actually use
(top-level scalars; `metadata` blocks carried, not interpreted) —
inventing a YAML parser for a locked venv without yaml would be worse.
Helpers are `compile()`-checked at load: a syntax error is a `SkillError`
with the line number, and the run refuses to start half-equipped.

### 3. The API validates before bytes land on disk

`PUT /api/v1/skills/{name}` (body `{skillMd, helpersPy?}`) validates:
name charset (`[a-z0-9][a-z0-9-_]{0,63}`), frontmatter name must equal
the directory, description required, and — before writing — the helper
source must COMPILE under the platform `python3 -I` (blocking child in a
worker thread; failure = 400 with the real `File "agent_helpers.py",
line N` fragment). A failed PUT never clobbers a stored skill.
`GET /api/v1/skills` lists, `GET …/{name}` serves content,
`DELETE` removes the directory (404 honest).

### 4. Run↔skill binding is durable

`POST /api/v4/runs` accepts a local `skills: [names]` array (the vendored
document has no such field — documented local extension). Unknown names
are a 400 naming them; known names persist as a JSON array in the
`runs.skills` column (migration 8) and echo on run detail. The worker
consumes skills from env today; the durable binding makes the run record
self-describing for the acceptance gate and future dispatch work.

## Consequences

- The registry is operator-facing: skills come from the platform owner
  (or the PUT API), not from a web page. Sandboxing helper execution is
  M3-01's Split Sandbox — until then helpers run in the worker process,
  which the docs say plainly.
- The SDK gate is untouched (49 PASS / 2 EXPECTED-FAIL): no vendored
  skill legs exist.
- Tests: 8 python tests (frontmatter subset, helpers compile/exec,
  REAL browser-use 1.0.9 registration smoke — helpers land in
  `tools.registry.functions`, runner wiring with the fake module), and 2
  Rust HTTP tests (registry CRUD + validation incl. real python syntax
  rejection; run create validation + persistence + honest null).

## References

- `python/host_worker/skills.py`, `python/host_worker/agent_runner.py`,
  `python/host_worker/worker.py`
- `crates/api-server/src/skills.rs` (registry + routes), `v4.rs`
  (run wiring), `crates/storage/src/runs.rs` (`set_skills`/`skills`), migration 8
- `python/tests/test_skills.py`, `crates/api-server/tests/v4_compat.rs`
