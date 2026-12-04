---
name: verification-and-zero-stub-gate
description: Enforce strict compilation, automated testing, security verification, and zero-stub quality gates before any task or milestone is marked complete.
---

# Skill: Verification & Zero-Stub Quality Gate

No task is complete without real exit-code-0 command evidence:
- Rust: `cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
- Python: `cd python && uv run --frozen ruff check . && uv run --frozen pytest -v`
- UI: `cd ui && pnpm typecheck && pnpm lint && pnpm test && pnpm build`
- Hygiene: `python3 scripts/agent_status.py --strict` (zero `todo!()`, `unimplemented!()`, `NotImplementedError`, `TODO: implement`, `coming soon`).
Save milestone summaries to `docs/release/M<N>_EVIDENCE.md` and push to GitHub.
