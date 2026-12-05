# ADR-017: Local-LLM Reliability Layer — Discovery-Driven Clamp, VRAM Slot
# Scheduler, Real Search Backends, Independent Judge, Qualification Suite (M1-07)

- **Date:** 2026-12-05
- **Status:** Accepted
- **Milestone / Task:** M1-07
- **Decider:** Autonomous Agent

## Context

PSD §3.2 / PRD FR-06 define the Local-LLM Reliability Layer: dynamic
`max_context_chars` clamping from server metadata, a GPU/VRAM slot
scheduler (admission semaphore per `(provider_id, model_id)` with
configurable `max_concurrent_turns` + loaded-model affinity), Text-Only
DOM Mode for non-VLM models, a local web search tool (SearXNG /
DuckDuckGo) replacing billed `web_search=True`, an independent post-run
completion judge, and a per-model Capability Qualification Suite storing
structured capability results.

Facts established from the pinned browser-use 1.0.9 source (`agent/
service.py:270`, `agent/loop.py:136,207`): `Agent(**kwargs)` honors
`use_vision=False` — "no screenshot reaches the model" — and the loop
annotates such steps with "(screenshot not shown: use_vision=False; read
the page as text)". That IS the Text-Only DOM Mode seam; no fork needed.
PSD §3.1: "When `independent_judge_model` is configured, pass
`judge=False` to `Agent` and let Rust/worker run a separate post-run
judge call after `Agent.run()` returns."

## Options Considered

1. **Keep `LBAP_MODEL_CTX_TOKENS` as the clamp authority.** Rejected: the
   discovery engine (M1-06, ADR-016) already returns LIVE
   `context_window_tokens` per model; a hand-set env var invites drift
   and stale OOMs. The spec JSON's `ctx_tokens` is now authoritative
   (`resolve_ctx_tokens`); the env var only fills the gap when the server
   never advertised a length; `None` keeps browser-use's stock 240k
   budget instead of guessing.
2. **Fork browser-use for text-only mode.** Rejected: upstream already
   implements it behind `use_vision=False`; LBAP passes it through the
   new `RunnerConfig.use_vision`, defaulting to False (safe for local
   non-VLM models and privacy) and True only when the discovery engine
   flagged `vision: true`.
3. **Scheduler keyed per provider only.** Rejected: two models on one
   LM Studio instance contend for the same GPU; the slot key is the
   `(provider_id, model_id)` pair. `acquire_among` implements loaded-model
   affinity: try candidates in loaded-first stable order without waiting;
   only when EVERY candidate is saturated does it block — and it blocks on
   the first (loaded) candidate rather than pulling a second model into
   VRAM.
4. **`requests`/`httpx` for search backends.** Rejected: stdlib
   `urllib.request` with an injectable opener covers both backends and
   keeps the worker dependency set frozen (uv.lock discipline).
5. **Judge failure = task failure.** Rejected: a broken judge must never
   fake certainty in either direction — every judge failure becomes
   `is_successful=null` ("uncertain") with the reason recorded, persisted
   independently of `run_status` (PSD §4 field list).

## Decision

- **Clamp (Python):** `worker.resolve_ctx_tokens(spec_json, ctx_env)`
  with strict validation (bools/strings/non-positive rejected as typed
  problems, never crashes); parity pinned by
  `test_clamp_matches_rust_for_discovered_ctx` (8192 → 17694 on both
  languages).
- **Slot scheduler (Rust):** `agent-runtime/src/slot_scheduler.rs` —
  `SlotScheduler` with per-(provider, model) `Arc<Semaphore>` map,
  RAII `SlotPermit` (drop releases), `try_acquire` (non-blocking),
  `loaded_first_order` (stable partition), `acquire_among` (affinity +
  saturated-blocks-on-first), zero-limit rejection.
- **Search (Python):** `host_worker/search_backends.py` —
  `searxng_backend` (JSON API, results → title/url/snippet),
  `duckduckgo_lite_backend` (Lite HTML parsed with stdlib `html.parser`,
  `base_url` injectable for fixtures), `configure_from_env`
  (`LBAP_LOCAL_SEARCH_BACKEND` ∈ off/searxng/duckduckgo, loud typed
  startup errors) wired into `serve_once` before any task runs; the
  existing honest-unavailable default is unchanged.
- **Judge (Python):** `host_worker/judge.py` — pydantic-ai `Agent` with
  `output_type=JudgeVerdict` (`is_successful` true/false/null, `is_done`,
  `reasons`), judge model built from `LBAP_JUDGE_SPEC_JSON` via the SAME
  `build_model` contract; all construction+run failures → uncertain
  verdict with reason (Agent construction is INSIDE the try — caught by
  a real test using a non-iterable model object).
- **Qualification (Python):** `host_worker/qualification.py` — probes a
  real OpenAI-compatible surface: reachable (`GET /v1/models`), chat,
  tool_calling (function-tools request → tool_calls), structured_json
  (`response_format: json_object` parses), vision_screenshot (data-URL
  1×1 PNG, only probed when spec says vision; `null` = not applicable ≠
  failed), streaming_cancel (SSE first chunk then early close),
  context_window_tokens (from discovery metadata),
  tokens_per_sec (completion tokens / measured wall time), and
  python_repl_exec (local sandbox probe). Every probe fails
  independently; unreachable servers short-circuit with the remaining
  capabilities `null`, never fabricated. Runnable via
  `python -m host_worker.qualification --spec ... --out results.json`.

## Consequences & Verification

- Positive: clamp inputs can no longer drift from the real server;
  multi-agent teams queue per model instead of thrashing VRAM; local
  search is real and pluggable; the judge's uncertainty is honest and
  persistent; the qualification suite gives per-model truth instead of
  vendor promises.
- Trade-offs: DuckDuckGo Lite parsing is HTML-scraping (brittle by
  nature — kept as the SECOND choice after self-hosted SearXNG and
  isolated in one parser class); the judge costs one extra local LLM
  call per run; qualification's tokens_per_sec is wall-clock based, not
  server-reported (honest but noisier).
- Automated verification: **Rust 142 tests exit 0** (slot scheduler: 6 —
  limit enforcement under concurrency, independent slots, RAII release,
  stable loaded-first ordering, saturated blocking with timeout,
  zero-limit rejection); **Python 76 tests exit 0** (reliability seams 8,
  search backends 11 against a REAL local HTTP fixture, judge 5 with
  pydantic-ai TestModel + broken-model uncertainty path, qualification 5
  against a real SSE/tool/json/vision fixture, CLI write-out included);
  clippy `-D warnings` + `cargo fmt --check` clean; ruff clean +
  formatted; UI typecheck/lint/tests/build; `agent_status --strict` PASS.
