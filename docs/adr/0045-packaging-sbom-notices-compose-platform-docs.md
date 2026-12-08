# ADR-045: M4-05 Cross-Platform Packaging & Release Artifacts — Real .deb via dpkg-verified Structure, CycloneDX+SPDX SBOM from cargo metadata, Compose Self-Host Stack, Platform Build Scripts, Manual Docs

- **Status:** Accepted (2026-12-08)
- **Task:** M4-05 — "Implement Cross-Platform Packaging & Release Artifacts: Linux `.deb` (+ optional `lbap-netd` helper), Docker Compose self-hosted stack, macOS/Windows build/packaging scripts, SBOM (CycloneDX/SPDX), `THIRD_PARTY_NOTICES.md`, user/admin/security/API/MCP docs."
- **Extends:** PSD §2 (repo layout reserves `packaging/`), PSD §3.4 (rootless container / `lbap-netd` helper posture), M4-06 (the release gate consumes these artifacts).

## Context

M4-05 is the artifact plane: what a user actually installs and what a distributor must ship. The sandbox HAS the real Debian tooling (`dpkg-deb` 1.22.22, `ar`), so Linux packaging can be validated with the REAL package manager backend instead of structural guesses — the same discipline as the PG/S3 real-server suites (ADR-041/042). SBOM and notices must be GENERATED, not hand-written: the workspace pulls 474 crates (cargo metadata), and inventing their licenses/versions would be fabrication.

## Decision

### 1. Real `.deb` builder (`packaging/build_deb.py`) — verified by dpkg-deb

- The builder assembles a REAL Debian binary package: `ar` archive with `debian-binary` ("2.0\n"), `control.tar.gz` (`./control` with Package/Version/Architecture/Maintainer/Depends/Description + maintainer scripts), `data.tar.gz` (staged files under `/usr/bin`, `/usr/lib/lbap`, `/usr/share/doc/lbap`). Pure stdlib (tarfile + hand-rolled ar writer — `ar` is a trivial format: 60-byte headers, no compression).
- Input is a STAGING DIRECTORY (built by `packaging/build-linux.sh` which runs `cargo build --release` + assembles the python worker), so the builder is testable without compiling the workspace in CI.
- **Validation is REAL**: pytest builds a .deb from a staged fixture and runs `dpkg-deb --info` (control fields parsed back) and `dpkg-deb --contents` (staged paths present) — the actual Debian backend accepts the package. `dpkg-deb --build` cross-check would bypass our writer; we validate OUR output with the real reader, which is the stronger property.

### 2. SBOM from cargo metadata (`packaging/gen_sbom.py`) — CycloneDX 1.5 + SPDX 2.3

- Source of truth: `cargo metadata --format-version 1` (offline, exact versions/licenses from the resolved graph). CycloneDX: `bomFormat: CycloneDX`, `specVersion: 1.5`, serialNumber (UUIDv4), `metadata.component` (the workspace application), `components[]` with `type: library`, `name`, `version`, `purl: pkg:cargo/<name>@<version>`, and `licenses[]` from the SPDX expression field. SPDX 2.3: `packages[]` with `SPDXID`, `name`, `versionInfo`, `licenseConcluded`, `downloadLocation`/`homepage`.
- Honest license handling: 473/474 packages carry an SPDX license expression; the one without is OUR internal crate (`acceptance`), which inherits the workspace license. Both generators mark workspace members distinctly (role: application/library) and never invent a license — a missing license renders as `NOASSERTION` (SPDX) / omitted (CycloneDX), and the test asserts the count of NOASSERTION equals the count of license-less packages.
- pytest validates: JSON parses, spec versions correct, component count == package count (minus root duplication rules), purls well-formed for a sample + spot-check exact versions against Cargo.lock-parsed pairs, every dependency name/version pair in the SBOM exists in Cargo.lock.

### 3. `THIRD_PARTY_NOTICES.md` generated (`packaging/gen_notices.py`)

- One section per dependency: name, version, license expression, homepage/repository. Generated deterministically from cargo metadata; the file carries a DO-NOT-EDIT header pointing at the generator. pytest: header present, ≥ 400 crate sections, deterministic re-run is byte-identical, and license expressions match the SBOM's.

### 4. Docker Compose self-hosted stack (`packaging/compose.yaml` + `Dockerfile`)

- `compose.yaml` services: `postgres` (postgres:16-alpine, healthcheck, volume), `minio` (S3-compatible artifacts backend), `api-server` (builds from the repo-root multi-stage Dockerfile: cargo-chef-style release build + python worker installed, EXPOSE 8080), `host-worker` (same image, different entrypoint). Compose is validated by YAML parse + structural assertions in pytest (all build contexts exist, healthchecks reference real endpoints, volumes declared).
- **Honest boundary**: no docker daemon in this sandbox — images are NOT built here; the Dockerfile and compose file are validated structurally and the live build is the release host's step (recorded in evidence).

### 5. Platform build scripts (`packaging/build-{linux,macos}.sh`, `build-windows.ps1`)

- Linux: cargo release build, stage binaries + python worker, run gen_sbom/gen_notices, build .deb. macOS: cargo release build + stage (no .deb; tar.gz artifact). Windows: cargo release build + stage + zip (PowerShell 7+).
- Validation: `bash -n` for the shell scripts (real syntax check); the .ps1 gets structural assertions (param block, staged paths match Linux layout minus .deb) — pwsh is not installable in this sandbox, recorded as a boundary.

### 6. Manual docs (`docs/manual/{user-guide,admin-guide,security,api,mcp}.md`)

- Grounded in what M0–M4 ACTUALLY shipped (no aspirational features): user guide (runs, sessions, queues, live viewer, handoff, profiles), admin (config surfaces incl. `LBAP_APPROVAL_ALLOW_DOMAINS`/`LBAP_MAX_AUTO_PAYMENT_CENTS`, backup/restore CLI, OIDC setup, teams/roles), security (egress split-plane, approvals/digests, scoped tokens, zero-PAN posture, TLS relay + NSS injection trust bootstrap), API (cloud-v4 compat routes, capability tokens), MCP (cli tools). Cross-linked from `docs/manual/README.md`.

### 7. `lbap-netd` — explicitly deferred

- The task text marks the helper OPTIONAL; PSD §3.4 uses it only when rootless-container egress is unavailable. Deferring keeps M4-05 verifiable end to end without inventing a network daemon's semantics; M4-06's clean-environment tests will detect honestly and document the fallback posture. Recorded in TODO as its own future atomic task.

## Consequences

- New top-level `packaging/` + repo-root `Dockerfile`; no workspace members added. Python-side tests live in `python/tests/test_packaging.py` (the existing pytest suite; CI runs them already).
- dpkg-deb presence is asserted (skip-with-honest-mark if absent, so CI ubuntu runners pass and odd environments degrade visibly).
- M4-06 can consume: `.deb` path, SBOM paths, notices, compose stack, and the manual docs as release-gate inputs.
