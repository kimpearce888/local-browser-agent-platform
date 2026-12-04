# Verified Completed Tasks Ledger — LBAP v5.0

> **Strict Rule:** A task may ONLY be added here after:
> 1. All code compiles cleanly with zero errors.
> 2. Real automated tests or verification commands ran and exited `0`.
> 3. `python3 scripts/agent_status.py --strict` reports zero forbidden stubs.
> 4. Changes are committed and pushed to GitHub (`origin main`), with the exact commit SHA recorded below.

---

## Milestone 0: Bootstrap, Research Verification & Skeleton

| Task | Completed (UTC) | Evidence & Verification | Commit |
|---|---|---|---|
| **M0-01** Verify GitHub remote + spec presence + invariant alignment | 2026-12-04 | `git push` of starter commit `2d333b7` to `origin main`; PRD/PSD present in `docs/specs/`; ARCHITECTURE_INVARIANTS reviewed against spec | `2d333b7` |
| **M0-02** `bootstrap_workspace.py` → ENVIRONMENT.json | 2026-12-04 | Probe ran, wrote `.agent/memory/ENVIRONMENT.json` (Linux x86_64, 2 CPU, Python 3.12.16, uv 0.13.12, Node 24.23.0, FFmpeg 7.1.5; rustc 1.100.1 + pnpm 9.15.9 installed this session; no GPU/Chromium; all LLM ports closed) | `c99227f` |
| **M0-03** Pin `browser-use` + transitive lock; ADR-009 | 2026-12-04 | Live PyPI queries; `python/pyproject.toml` pins `browser-use==1.0.9` (verified latest stable — `1.0.11` does NOT exist on PyPI, ADR-009); `uv.lock` resolves 70 packages; `uv sync --frozen` + `ruff check` + `pytest` (21 passed) exit 0; ADRs 009/010/011 written, DECISION_LOG + RESEARCH_NOTES updated | `c99227f` |
| **M0-04** Vendor Cloud V4 OpenAPI + provenance | 2026-12-04 | `docs/reference/browser-use-cloud-v4.openapi.json` (OpenAPI 3.1.0, 36 paths, 304214 bytes, SHA-256 `5f71836be641f3488deb7c3ff963ac2c5905bdeaa1f1f7eab8b1f5b35c084c27`) + `browser-use-cloud-v4.provenance.md` with append-only ledger | `c99227f` |
| **M0-05** Scaffold 8-part workspace + build/test gates | 2026-12-04 | 7 Rust crates + `python/host_worker` + `ui/` written with real tested logic (zero stubs); `cargo fmt --check` / `cargo clippy -D warnings` / `cargo test --workspace` (48 passed) exit 0; `pnpm typecheck && lint && test (2) && build` exit 0; `docs/release/M0_EVIDENCE.md` | `c99227f` |
| **M0-06** Milestone 0 Gate | 2026-12-04 | All gate commands in `docs/release/M0_EVIDENCE.md` §1 exit 0; `agent_status.py --strict` PASS (0 stubs); tag `m0-verified` pushed | `fee02db` |

## Milestone 1: Core Local Agent + Browser Infra + Local LLM Excellence

| Task | Completed (UTC) | Evidence & Verification | Commit |
|---|---|---|---|
| **M1-01** `core-domain` entities, IDs, state machines, error taxonomy, event envelope | 2026-12-04 | Full set implemented + tested: UUIDv7 `LbapId` (ordering/serde), Run state machine (PSD §4 graph), `Session` (single-browser owner), `BrowserLifecycle` (provision→ready→attached→drain→released/crashed), `Profile`+`ProfileLease` (exclusive, non-idempotent re-acquire, CAS-ready revision), `ViewerLease`/`InputLease` (agent/human/readonly, non-stealable, viewport lock), `DomainError` taxonomy (+`InvalidLifecycle`), durable `EventEnvelope`. Rust gate: fmt/clippy `-D warnings`/`cargo test --workspace` = **57 tests exit 0** | `2f35c2b` |
| **CI-fix** `pnpm/action-setup@v4` version error on GitHub Actions | 2026-12-04 | `ui/package.json` gained `"packageManager": "pnpm@9.15.9"`; pitfall #15 recorded; web-ui job now GREEN (all 4 CI jobs success on `e01bebd`) | `2f35c2b` |
| **M1-02** SQLite WAL engine, migrations, event log, idempotency keys, atomic XDG artifact/workspace store | 2026-12-04 | Migration 0002 `runs` (PSD §4 separated result fields, `UNIQUE (project_id, idempotency_key)` nullable) + `RunStore` (atomic create-or-get, graph-checked transitions deriving `is_done`, independent setters for final_result/structured_output/judgement/usage/is_successful, ZDR purge incl. events) + `ArtifactStore` (LBAP_DATA_DIR → XDG_DATA_HOME/lbap → ~/.local/share/lbap; component validation, symlink refusal, canonical-escape check, temp+rename atomic writes, purge) + `RunState::FromStr` + ADR-012. **Rust gate 75 tests exit 0** (storage 8→25), clippy `-D warnings` clean; Python 21 + UI 2 re-verified on rebuilt sandbox; `agent_status --strict` PASS | `d5c0e03` |
| **M1-03** `browser-runtime` Chromium manager: pinned CfT + SHA-256, process groups, user_data_dir, profile leases, clean teardown | 2026-12-04 | ADR-013. Google publishes NO artifact hashes (audited live: 2683 versions, `{platform,url}` only) → trust anchor = repo `browsers.lock.json` with digest computed from an actual download of CfT `158.0.8127.107` linux64 (208,053,173 bytes → `6cd5523d…53f7`, double-checked) embedded via `include_str!`; installer: injectable fetch → digest verify BEFORE extract → zip 9.9.0 → whole-tree exec-bit repair (pitfall #16: crashpad posix_spawn crash) → `install.sha256` binary record, cache reuse re-hash, corrupt-cache self-heal, unpinned-platform/drift refusal. `supervisor.rs`: `process_group(0)` (pgid==pid), two-phase TERM→KILL `killpg` teardown with verified reap, `ProfileLease` enforced pre-spawn + released only after verified exit, dedicated `user_data_dir` w/ symlink refusal, DevToolsActivePort poll → `cdp_port`/`ws_path` for M1-04. **Real-Chromium live smoke PASSED** (launch→port→teardown→lease release); hermetic gates: **Rust 92 tests exit 0**, Python 21, UI 2+build, strict PASS; evidence in `docs/release/M1_EVIDENCE.md` | (M1-03 commit) |
