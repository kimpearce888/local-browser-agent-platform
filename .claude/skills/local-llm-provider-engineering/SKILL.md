---
name: local-llm-provider-engineering
description: Build first-class local LLM integrations for LM Studio, Unsloth Studio, Ollama, llama.cpp, vLLM, and SGLang with context clamping, VRAM scheduling, and real capability qualification.
---

# Skill: Local LLM Provider Engineering

- **LM Studio (0.4+):** Discovery/load/unload at `/api/v1/models*`; tool-calling inference at `/v1/chat/completions` or `/v1/responses` (NEVER `/api/v1/chat`).
- **Unsloth Studio:** Support `127.0.0.1:8000`/`8888` with mandatory `Authorization: Bearer sk-unsloth-...` stored in vault; OpenAI & Anthropic dialects.
- **Ollama:** Probe `/api/tags` + `/api/show` (`num_ctx`, capabilities); inference at `/v1/chat/completions`.
- **Dynamic Context Clamping:** Query loaded `ctx_tokens` and pass `max_context_chars = int(ctx_tokens * 3.0 * 0.72)` to `browser-use`.
- **GPU/VRAM Slot Scheduler:** Model-affinity admission queue keyed by `(provider_id, model_id)` to stop single-GPU VRAM thrashing across concurrent agents/teams.
- **Small-Model Safeguards:** Opt-in Local-Model Assist Prompt (`browser-harness` idioms), consecutive-traceback circuit breaker, non-VLM text-only DOM mode, and real deterministic per-model Capability Qualification Suite.
