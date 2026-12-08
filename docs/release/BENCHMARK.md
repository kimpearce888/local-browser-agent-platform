# Benchmark Report — LBAP v1.0.0 release gate

Measured on THIS machine (Intel(R) Xeon(R) Processor, 2 logical cores, 3.9 GiB RAM, kernel 5.10.134-013.15.kangaroo.al8.x86_64/x86_64, Python 3.12.16). Every number below is a wall-clock measurement taken during the M4-06 gate run with `time.perf_counter` around the exact command shown. Cross-machine comparison is NOT valid; floors exist only as regression guards.

| Measurement | Wall time | Command |
|---|---|---|
| SBOM generation (CycloneDX 1.5 + SPDX 2.3, 474 packages) | 0.45s | `python3 packaging/gen_sbom.py --out-dir /home/z/my-project/lbap/target/bench-sbom` |
| .deb build + dpkg-deb --info/--contents readback | 0.01s | `packaging/build_deb.py + dpkg-deb` |
| Rust approval hot-path bench (100k digest + 100k gate) | 1.85s | `cargo test -p policy-security --test m4_06_bench -- --nocapture` |
|   BENCH action_digest: 100000 ops in 1.341s -> 74578 ops/sec | — | `printed by the bench test` |
|   BENCH gate_checkout: 100000 ops in 287.130ms -> 348275 ops/sec (100000 auto decisions) | — | `printed by the bench test` |

## Regression floors (in-test asserts, not claims)

- `action_digest` and `gate_checkout` carry profile-calibrated regression
  floors — > 100,000 ops/sec in release builds, > 50,000 ops/sec under
  `debug_assertions` (the numbers above are a DEBUG run). A pathological
  approval-engine regression fails the gate instead of publishing a sad number.
- All packaging tests (SBOM == Cargo.lock, .deb readback by dpkg-deb, notices
  determinism) are correctness gates; their wall times are recorded above for context.
