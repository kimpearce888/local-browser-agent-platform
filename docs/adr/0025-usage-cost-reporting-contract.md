# ADR-025: Usage & Cost Reporting Contract (M2-04)

**Status:** Accepted · **Date:** 2026-12-05 · **Milestone:** M2-04
**Complements:** ADR-022 (durable layer), ADR-024 (SDK gate)

## Context

`SessionCostResponse` and `RunSummary` carry token totals and cost, but
before M2-04 every number was honestly zero: the worker captured a usage
dict from browser-use yet only reported `steps`/`has_errors`, and nothing
documented which usage JSON keys the facade aggregates. The HANDOVER
requires real, non-zero token totals with a verified reporting path.

## Decision

### 1. Canonical usage JSON (the wire contract)

`run.done` carries `usage` persisted by `RunStore::set_usage`:

```json
{"inputTokens": int, "outputTokens": int, "steps": int, "hasErrors": bool, "costUsd"?: float}
```

- `inputTokens`/`outputTokens` come from browser-use 1.0.9's
  `result.usage` dict (`input` / `output` keys, summed across steps by
  the engine itself — including failed steps, per its own contract).
- `steps` from `result.number_of_steps()`, `hasErrors` from
  `result.errors()` — both defensive: an unexpected result shape
  degrades to zeros and never crashes the run.
- `costUsd` is present ONLY when `result.cost_usd` is a number, i.e.
  when genai-prices (inside browser-use) actually knows the backend
  model's price. Failed runs still report partial usage: tokens spent
  before a failure are real spend.

### 2. Cost honesty rule: the facade never invents prices

`usage_totals` reads `costUsd` from the durable usage JSON and nothing
else. LBAP runs arbitrary local models (LM Studio / Ollama, probed at
runtime) for which NO verifiable per-token price table exists, so the
facade must not multiply tokens by a made-up rate. When the worker
cannot price the model, `costUsd` is absent and cost totals stay
honestly `0.0000` while token totals still aggregate. Token totals are
the primary real number; cost becomes real when the price is known.

### 3. Dollar amounts are 4-decimal strings

The vendored document types cost fields as strings; formatting uses four
decimals so real sub-cent LLM usage (e.g. `"0.0042"`) survives instead of
collapsing to `"0.00"` — still a dollar-amount string, but honest about
magnitude.

### 4. The SDK gate asserts the contract

`scripts/sdk_compat_harness.py` now records a usage-totals assertion:
`runs.get()` must return integer `totalInputTokens`/`totalOutputTokens`
and a cost string, honestly zero before any worker report (the harness
runs without an LLM backend). The live gate is now 43 PASS /
4 EXPECTED-FAIL / 0 FAIL. The Rust side gains an HTTP-level test that
simulates the supervisor's `run.done` persistence (`RunStore::set_usage`)
and asserts non-zero `RunSummary` totals and summed
`SessionCostResponse` aggregation across runs — plus the unpriced-model
variant proving cost stays zero without invented pricing.

## Consequences

- M2-05+ (browser sessions, proxies) must follow the same rule for
  `browserCostUsd`/`proxyCostUsd`: real numbers only from real sources.
- A future real price table (if browser-use publishes one we can vendor
  with provenance) can move pricing into the facade — behind a new ADR,
  not silently.
- The usage JSON is durable state: ZDR purge removes it with the run.

## References

- `python/host_worker/agent_runner.py` (`_history_usage`)
- `crates/api-server/src/v4.rs` (`usage_totals`, `usd`)
- `crates/api-server/tests/v4_compat.rs::usage_reporting_makes_cost_totals_real`
- `scripts/sdk_compat_harness.py` (usage-totals gate assertion)
