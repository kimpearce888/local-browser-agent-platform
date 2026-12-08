# Release Evidence — LBAP v5.0, v1.0.0 (Milestone 4 Final Gate)

This file is the index of proof for the v1.0.0 tag. Every claim links
to the suite/ADR that verified it; the detailed per-milestone evidence
lives in `M0_EVIDENCE.md` … `M4_EVIDENCE.md`.

## Milestone gate chain

| Milestone | Evidence | Gate result |
|---|---|---|
| M0 | `M0_EVIDENCE.md` — workspace baseline, pinned browser-use, provenance-verified OpenAPI | strict PASS |
| M1 | `M1_EVIDENCE.md` — durable sessions/workspaces/queues, loopback LLM discovery | strict PASS |
| M2 | `M2_EVIDENCE.md` — real browser sessions, CDP gateway/multiplexer, human handoff | strict PASS |
| M3 | `M3_EVIDENCE.md` — split sandbox/egress, approvals, clusters, real-server suites (PG/S3) | strict PASS |
| M4 | `M4_EVIDENCE.md` — IAM dual-backend + OIDC/PKCE, payments/observer/TLS relay/NSS, packaging | strict PASS |

## This release (M4-06, ADR-0046)

- **Version**: workspace `1.0.0`; the `lbap version` output of the
  EXTRACTED release binary reports `1.0.0` (release gate step 2).
- **Clean-environment gate** (`packaging/release_gate.py` transcript,
  all steps PASS on the release host = this sandbox):
  1. install — release build of `lbap-api-server`/`lbap`/`mcp-cli`,
     staged and packed into `lbap_1.0.0_amd64.deb`, accepted by the
     REAL `dpkg-deb` backend, extracted with `dpkg-deb -x` (124.13s);
  2. install smoke — the EXTRACTED `lbap version` reports 1.0.0, the
     extracted api-server binary is present (>1 MiB);
  3. bootstrap — `lbap iam init` created the platform admin + genesis
     audit entry (restore REFUSES an empty chain by design, ADR-043);
  4. backup → wipe → restore → `lbap iam verify` — the audit chain
     re-verified on the restored store (0.01–0.04s per step);
  5. uninstall — DESTDIR removed, binary absent.
- **Benchmarks**: `BENCHMARK.md` (measured on the release host:
  Intel Xeon, 2 vCPU, 3.9 GiB — SBOM 0.45s for 474 packages; .deb
  build + real readback 0.01s; approval hot path 74.6k digests/sec and
  348k gate decisions/sec under debug profile, release floors asserted
  in-test at 100k ops/sec).
- **Full workspace battery at the gate**: `cargo test --workspace`
  465 passed / 0 failed (with `CARGO_PROFILE_DEV_DEBUG=0`; +2 vs
  M4-05: the `iam init` bootstrap roundtrip test and the
  profile-calibrated hot-path bench test);
  pytest 104 passed / 6 honest cargo-skips; ruff clean; PG parity 5/0
  on a real PostgreSQL 16; clippy `-D warnings` = 0; fmt clean;
  `agent_status.py --strict` PASS.
- **CI**: the gate commit's GitHub Actions run is ALL GREEN across
  five jobs (Rust build/clippy/tests + packaging suite, Python host
  worker, Web control plane, Storage backends on real servers, agent
  state/zero-stub gate).

## Artifact inventory (what v1.0.0 ships)

- `lbap_1.0.0_amd64.deb` — Debian package verified by dpkg-deb
  (binaries + python worker + SBOM + notices inside).
- `sbom.cdx.json` (CycloneDX 1.5) and `sbom.spdx.json` (SPDX 2.3) —
  proven EQUAL to Cargo.lock (474/474 pairs, set equality).
- `THIRD_PARTY_NOTICES.md` — 474 deterministic sections, CI
  drift-gated byte-for-byte.
- `packaging/compose.yaml` + root `Dockerfile` — self-host stack
  (postgres:16 + MinIO + api-server + host-worker), structurally
  validated; live image build = release host step.
- `docs/manual/` — user/admin/security/API/MCP guides, grounded in
  shipped routes and tools.

## Honest boundaries (carried, not hidden)

- No docker daemon / pwsh in the release sandbox: compose and the
  Dockerfile are structurally validated; the live image build runs on
  the deployment host.
- No Chromium/NSS runtime in the sandbox: NSS injection is verified
  structurally against the REAL NSS schema (ADR-044) and the trust
  decision end-to-end via a rustls client built ONLY from the
  injected cert9.db rows.
- Stripe field-level response shapes are the ADAPTER's contract,
  proven against a real local Stripe-shaped server; live-Stripe
  fidelity requires customer credentials from the vault.
- Benchmark numbers are from the gate host (2 vCPU sandbox); the
  floors are regression guards, not performance claims.
