# ADR-009: Pin `browser-use` 1.0.9 as the Verified Latest Stable Engine

- **Date:** 2026-12-05
- **Status:** Accepted
- **Milestone / Task:** M0-03
- **Decider:** Autonomous Agent (verified against LBAP v5.0 invariants)

## Context

AGENTS.md, PRD v5.0, PSD v5.0, and the pre-seeded `.agent/memory/RESEARCH_NOTES.md`
all assume `browser-use >= 1.0.11` (claimed released 2026-12-02) as the engine pin
for `python/pyproject.toml` and `python/uv.lock`. M0-03 mandates verifying the
latest stable `1.0.x` release against the live registry before locking, and the
"zero unverified claims" law forbids locking a version that cannot be observed.

## Research & Evidence

Live PyPI JSON API query (2026-12-04, `https://pypi.org/pypi/browser-use/json`):

- Latest stable release on PyPI is **`browser-use 1.0.9`** (sdist uploaded
  `2026-11-26T23:16:51Z`). No `1.0.10`, `1.0.11`, or any later `1.0.x` exists in
  the release list; the highest entry is `1.0.9`.
- `browser-use 1.0.9` requires Python `>=3.11,<4.0` and pins its transitive
  dependency tree exactly:
  - `browser-harness==0.1.13`
  - `genai-prices==0.2.1`
  - `google-genai==2.34.0`
  - `idna==3.20`
  - `mcp==2.3.0`
  - `pillow==12.3.0`
  - `pydantic-ai-slim[anthropic,google,openai]==2.66.0`
  - `pydantic==2.14.3`
  - `python-dotenv==1.2.4`
  - `uuid7==0.1.0`
- Registry maxima observed (for context): `browser-harness 0.1.15`,
  `pydantic-ai 2.78.0`, `mcp 2.3.0`, `pillow 13.0.0` — all newer than what
  `browser-use 1.0.9` pins, which confirms upstream pins exact versions and we
  must NOT float them.

## Options Considered

1. **Option A: Lock `browser-use==1.0.11` as written in the spec.** (Pros: literal
   spec compliance. Cons: `1.0.11` does not exist on PyPI — `uv lock` would fail;
   fabricating a pin violates the zero-unverified-claims law.)
2. **Option B: Lock `browser-use==1.0.9` (verified latest stable) and record the
   spec delta.** (Pros: real, resolvable, reproducible lock today; transitive tree
   pinned exactly by upstream. Cons: spec text says `>=1.0.11` until amended.)
3. **Option C: Use `browser-use>=1.0.9` floating range.** (Pros: auto-upgrades.
   Cons: breaks reproducibility and the exact-lock mandate in PRD FR-01.)

## Decision

**Option B.** `python/pyproject.toml` pins `browser-use==1.0.9` and
`python/uv.lock` locks the full transitive tree (including
`browser-harness==0.1.13`, `mcp==2.3.0`, `pillow==12.3.0`,
`pydantic-ai-slim==2.66.0`). Documentation references to `>=1.0.11` are
interpreted as "the verified latest stable `1.0.x`" with `1.0.9` being the
current truthful answer; when upstream publishes `>=1.0.11`, M0-03 re-verification
re-runs and the pin is bumped with a new research entry. The host worker asserts
the installed version against the lock at startup, so any drift fails fast.

## Consequences & Verification

- Positive impacts: an actually-resolvable lockfile; version assertions at worker
  startup become testable; upstream pins preserved exactly.
- Trade-offs / risks mitigated: honesty gate satisfied (no fictional version);
  spec delta documented here and in `RESEARCH_NOTES.md` instead of silently
  ignored.
- Automated test(s) enforcing this decision: `python/tests/test_versions.py`
  asserts `importlib.metadata.version("browser-use") == "1.0.9"` (and the pinned
  transitive deps) against `uv sync --frozen`.
