# ADR-016: Loopback-only Provider Discovery Engine + Explicit Dialect (M1-06)

- **Date:** 2026-12-05
- **Status:** Accepted
- **Milestone / Task:** M1-06
- **Decider:** Autonomous Agent

## Context

PSD §3.2 requires the Local-LLM Provider Engine to auto-discover models on
LM Studio (0.4+ v1 REST, split lifecycle vs inference planes), Unsloth
Studio (mandatory `Bearer sk-unsloth-...` from the vault), Ollama
(`/api/tags` + `/api/show` for `num_ctx` and vision), and the
OpenAI-compatible family (llama.cpp / vLLM / SGLang / generic), keeping
`ProviderKind`/`default_ports` backward-compatible and reusing ADR-014's
loopback-only posture for probes. Workers receive the resolved model via
`LBAP_MODEL_SPEC_JSON` (`host_worker/model_factory.py`).

Upstream response shapes were pinned from PRIMARY docs before coding
(2026-12), not from memory:
- **LM Studio v1 REST** (`lmstudio.ai/docs/developer/rest/list`):
  `GET /api/v1/models` → `{"models":[{key, type(llm|embedding|decision),
  publisher, architecture, quantization{name,bits_per_weight}, size_bytes,
  loaded_instances[{id, config:{context_length}}], max_context_length,
  format, capabilities{vision, trained_for_tool_use}}]}`. Note: the v1
  identifier field is `key` (NOT `id`), there is no `object`/`state` field,
  and the loaded/unloaded distinction lives in `loaded_instances`.
- **Ollama** (`github.com/ollama/ollama docs/api.md`): `/api/tags` →
  `{"models":[{name, model, modified_at, size, digest, details{...}}]}`;
  `POST /api/show {"model":...}` → `model_info` with dot-namespaced keys
  where context length appears as `"<arch>.context_length"` (e.g.
  `llama.context_length: 8192`) and vision is a `capabilities` array entry
  (`["completion","vision"]`). The docs' llava example carries NO
  `projector_info` — vision detection uses `capabilities`, with the key
  suffix match tolerating architecture drift.

## Options Considered

1. **reqwest for probing.** Rejected: adds a large TLS-enabled dependency
   tree for a client that must never leave loopback; a minimal
   `Connection: close` HTTP/1.1 GET/POST-JSON client over tokio
   `TcpStream` (~60 lines) has no attack surface to configure and reads
   to EOF, so Content-Length and streamed responses both work.
2. **Sniff the dialect from the base_url.** Rejected (caught in self
   review): dialect is operator configuration. `Dialect` is an explicit
   enum with provider defaults — Unsloth Studio defaults to
   `anthropic` (its native surface is `/v1/messages`, per
   `inference_path`), everything else defaults to `openai`; an explicit
   override always wins.
3. **Filter discovery to LLMs only.** Rejected: the engine reports what
   the server advertises (`model_type` field); agent-runtime consumers
   filter. Embedding/decision models are real inventory.
4. **Reuse browser-runtime's `parse_loopback_ws_url`.** Rejected: that
   crate is WS-specific and would drag the gateway into agent-runtime's
   dependency graph; `validate_loopback_url` mirrors the SAME posture
   (only `127.0.0.1`/`localhost`/`[::1]`, plain `http://`) and rejects
   non-loopback targets BEFORE any network byte.

## Decision

- `agent-runtime/src/discovery.rs`:
  - `validate_loopback_url` (ADR-014 posture, mirrored);
  - minimal loopback probe client with 5 s timeouts (`PROBE_TIMEOUT`);
  - `discover(kind, base_url, bearer)` per provider:
    LM Studio → `/api/v1/models` (ctx policy: the LOADED instance's
    `config.context_length` wins, `max_context_length` is the fallback —
    the clamp formula must reflect what inference actually gets);
    Ollama → `/api/tags` then `/api/show` per model (ctx from the
    `<arch>.context_length` suffix match; vision from `capabilities`);
    Unsloth Studio → `/v1/models` WITH the vault-provided bearer, and the
    engine refuses to send ANY request when no bearer is configured;
    llama.cpp/vLLM/SGLang/generic → `/v1/models` with optional
    `max_model_len` mapped to ctx (absence tolerated);
  - `DiscoveredModel` (provider, model_id, model_type, ctx_tokens, vision,
    loaded) and `ResolvedModelSpec` (provider, base_url, model, ctx_tokens,
    vision, dialect) — the spec serializes to the exact
    `LBAP_MODEL_SPEC_JSON` contract the Python worker consumes (parity
    test in `python/tests/test_model_factory.py` builds a REAL Pydantic AI
    model from the Rust-side JSON fixture).
- `ProviderKind::parse`/`all_kinds` added (wire-name round-trip,
  exhaustive iteration); existing `as_str`/`inference_path`/
  `discovery_path`/`default_ports` untouched — backward compatible.
- Raw `sk-unsloth-...` keys never enter configs, logs, or argv: the
  supervisor resolves the vault REFERENCE and passes the bearer only in
  the Authorization header of the probe; tests assert the exact header
  reaches the wire and that unauthorized probes 401 without it.

## Consequences & Verification

- Positive: one engine now covers all seven provider kinds; context
  clamp inputs come from live servers (loaded-instance-aware); the
  worker spec contract is pinned by tests on BOTH languages; non-loopback
  misconfiguration fails fast with a typed error and zero network I/O.
- Trade-offs: the probe client speaks HTTP/1.1 without TLS or chunked
  parsing (loopback-only by design; `Connection: close` keeps both common
  local servers supported); Ollama discovery is sequential (tags → show
  per model) — fine for local inventories, and honest about loaded state
  (`/api/ps` integration is M1-07+).
- Automated verification: **Rust 136 tests exit 0** (agent-runtime 25→36:
  LM Studio loaded-ctx priority + vision, Ollama tags/show ctx+vision,
  Unsloth no-bearer-refusal + exact-header + 401 path, OpenAI-family
  `max_model_len` mapping across four kinds, non-loopback/HTTPS/garbage
  URL rejection before any network, unreachable port, malformed shape,
  dialect defaults/overrides, worker-contract JSON, clamp seam, wire-name
  round-trip); **Python 47 tests exit 0** (Rust spec JSON builds a real
  `OpenAIChatModel`; malformed specs → typed errors); clippy `-D warnings`
  clean; ruff clean + formatted; UI 2 tests + build; strict PASS.
