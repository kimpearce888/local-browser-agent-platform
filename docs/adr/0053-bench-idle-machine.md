# ADR-053: Throughput Benches Run Only on an Idle Machine

- **Status:** Accepted (2026-12-08)
- **Task:** M6-02 — CI-stability fix forced by the M6-01 push: the
  `Rust Build, Clippy & Tests` CI job failed on
  `approval_hot_path_throughput_is_reported_and_floored` (36-37k
  ops/s < the 50k debug floor) on a shared runner.
- **Extends:** ADR-046 §3 (the hot-path bench), ADR-051 (which first
  recorded "throughput benches need an IDLE machine" in the M5
  evidence).

## Context

The bench floors are profile-calibrated regression guards (50k ops/s
debug, 100k release). On an idle development machine they pass with
margin; on a shared CI runner the machine is NOT idle and the same
code dips below the floor. ADR-051 recorded the sensitivity but did
not formalize it — the bench kept running in PSD §5 gate 1
(`cargo test --workspace`), so CI stayed flaky: green when the runner
happened to be fast, red when not. The M6-01 push hit exactly that.

## Decision

1. `m4_06_bench.rs` gains `#[ignore = "throughput floor needs an
   idle machine; run via release_gate.py / local battery (ADR-053)"]`
   — PSD §5 gate 1 becomes deterministic everywhere.
2. `packaging/release_gate.py` gains step 6: it runs the bench
   EXPLICITLY (`cargo test -p policy-security --test m4_06_bench --
   --ignored --nocapture`) as the hot-path gate on the operator's
   idle machine — the regression guard keeps its teeth, they are
   just aimed where the measurement is valid.
3. The local full battery (HANDOVER) runs the gate before pushing,
   so every pushed commit has had the bench pass on this machine.

## Consequences

- CI no longer flakes on runner load; a REAL throughput regression
  still fails the release gate (and the failing step names the
  ops/sec it saw, so the evidence trail is unchanged in spirit).
- The bench's printed numbers remain the same profile-calibrated
  floors; nothing about the guard's strictness changed.
