# ADR-046: M4-06 Milestone 4 Final Release Gate — Version 1.0.0, Measured Benchmarks, Clean-Environment Install/Backup/Restore, RELEASE_EVIDENCE

- **Status:** Accepted (2026-12-08)
- **Task:** M4-06 — "Full workspace tests, clean-environment install/uninstall/backup/restore tests, benchmark report on measured hardware, `scripts/agent_status.py --strict` green, complete `docs/release/RELEASE_EVIDENCE.md`, push to GitHub, tag `v1.0.0`."
- **Extends:** ADR-045 (the .deb, SBOM, notices, platform scripts are the gate's INPUTS), ADR-043 (backup/restore CLI is the gate's data-plane subject).

## Context

M4-06 is a GATE, not a feature: it assembles proof that what M0–M4
built installs, backs up, restores, and performs — on measured
hardware, from clean state. Everything it needs already exists and is
real; the gate's job is to RUN it end to end and record the numbers.

## Decision

### 1. Version becomes 1.0.0 at the gate

`[workspace.package] version = "1.0.0"` — the packaging consistency
test is updated in the same commit (it already names this moment).
The release .deb and artifacts carry 1.0.0; the git tag `v1.0.0`
points at the gate commit.

### 2. Clean-environment install / uninstall / backup / restore (`packaging/release_gate.py`)

Real, sequential, printed-PASS steps on THIS machine:

1. **Install**: `cargo build --release` (the true artifact), stage per
   `build-linux.sh`, build the .deb, then `dpkg-deb -x` into a FRESH
   DESTDIR (simulating extraction on a clean host — `dpkg -i` needs
   root, extraction exercises the same package bytes).
2. **Install smoke**: the EXTRACTED `DESTDIR/usr/bin/lbap` binary runs
   (`--help` exit 0) — the packaged binary is the real one, not a
   placeholder.
3. **Backup**: the extracted CLI drives the REAL IAM plane
   (`lbap iam backup --db <fresh> --out <archive>`) after seeding
   users/tokens via the same CLI (`iam user create` surface).
4. **Wipe + restore**: delete the database file, restore from the
   archive into a fresh one, `lbap iam verify` re-checks the audit
   chain — restore is verified by the chain hash, not by row counts
   alone.
5. **Uninstall**: remove DESTDIR and assert absence.

The gate is a plain script (not pytest) so its transcript — every PASS
line with measured durations — becomes release evidence verbatim.

### 3. Benchmark report on measured hardware (`docs/release/BENCHMARK.md` + `scripts/benchmark.py`)

Numbers from THIS machine, measured, not estimated:

- **Host**: CPU model/cores from `/proc/cpuinfo`, memory from
  `/proc/meminfo`, kernel — recorded verbatim.
- **Platform hot path (Rust)**: `crates/policy-security/tests/
  m4_06_bench.rs` times the REAL approval engine —
  `action_digest` (canonical JSON + SHA-256) and `gate_checkout`
  (policy.decide) over 100k iterations each — asserts a floor and
  PRINTS ops/sec; the evidence file quotes the printed numbers.
- **Packaging plane**: .deb build + dpkg-deb readback wall time,
  SBOM generation wall time, full pytest suite duration — measured
  with `time.perf_counter`.
- **Storage plane**: PG parity suite wall time (real server).

No invented baselines: the report states what was measured, with
which command, and that cross-machine comparison is not valid.

### 4. `docs/release/RELEASE_EVIDENCE.md`

Assembles the milestone evidence chain: M0→M4 evidence files (by
reference, one gate line each), the CI run for the gate commit (all
jobs green), the clean-env gate transcript, the benchmark summary, and
the artifact inventory (.deb, SBOM ×2, notices, compose stack,
manuals). Honest boundaries carried forward (no docker/pwsh in
sandbox; live image build = release host; Stripe field-level shapes =
adapter contract).

### 5. Gate order

version bump → release build → release_gate.py (install/smoke/backup/
restore/uninstall) → benchmark → battery re-run → RELEASE_EVIDENCE →
state/memory → push → CI green → **tag v1.0.0 on the gate commit**.

## Consequences

- The tag is meaningful: it points at a commit whose CI includes the
  packaging suite, whose artifacts were dpkg-verified, and whose
  numbers are in the evidence file. M4-06 is the LAST M4 task; the
  project then proceeds to M5 (or the next milestone sequence per
  PSD).
