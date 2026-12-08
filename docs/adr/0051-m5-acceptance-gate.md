# ADR-051: M5-05 — M5 Acceptance Gate (PSD §5 Door-Close for the M5 Series)

- **Status:** Accepted (2026-12-08)
- **Task:** M5-05 — the M5 acceptance gate, mirroring M3-08 (M3_EVIDENCE
  + `tag m3-verified`) and M4-06 (v1.0.0 `release_gate.py ALL PASS`).
- **Extends:** PSD §5 (Mandatory Verification Gates), the PSD §3.5 CLI/MCP
  sentences (already landed in M2/M4 and re-verified here), ADR-047..050
  (the four M5 payments).

## Context

M5 was the post-v1.0 debt-paydown series (M5-01..04 paid DEBT-01..04,
the last recorded deferrals). Its evidence accumulated incrementally in
`M5_EVIDENCE.md` but the series was never CLOSED the way M3 and M4
were: no gate section with per-criterion named evidence, and the
milestone tags `m3-verified` (explicitly promised by PROGRESS row #35),
`m4-verified`, `m5-verified` were never pushed.

Research also found one concrete PSD §5 gap: gate 3 requires
`cd ui && pnpm typecheck && pnpm lint && pnpm test && pnpm build` —
the CI "Web Control Plane" job ran typecheck/test/build but NEVER
`pnpm lint`. Locally all four pass (18 vitest tests), so the missing
step is a real gate hole, not a broken suite.

## Decision

1. **CI: add `pnpm lint` to the Web Control Plane job** — the PSD §5
   gate-3 four-line command runs verbatim in CI from now on.
2. **M5_EVIDENCE.md gains the "M5 ACCEPTANCE GATE" section**: each of
   the five PSD §5 gates maps to its named, re-run-at-this-commit
   evidence (fmt/clippy/workspace tests; pytest+ruff; the UI four-line
   gate with real output; strict zero-stub; the accumulated
   per-task sections above it).
3. **`packaging/release_gate.py` re-runs ALL PASS** at this commit —
   a regression assertion that the four M5 payments (auth layer,
   netd, dispatch supervisor, IAM flows) did not disturb the v1.0.0
   release surface (install, smoke, iam init, backup/wipe/restore,
   SBOM/NOTICES).
4. **Tags `m3-verified`, `m4-verified`, `m5-verified` are pushed**:
   m3 at the M3-08 gate commit (81831ec), m4 at the M4-06 v1.0.0
   gate commit (f339c05), m5 at this close-out commit. Tags point at
   already-verified history — no history is rewritten.

## Consequences

- Every milestone M0–M5 now has BOTH an evidence file and a tag; the
  PSD §5 discipline holds end-to-end.
- `pnpm lint` is enforced in CI — a UI lint regression can no longer
  ship silently.
- The next atomic task after this is chosen from NEW recorded debt or
  further hardening; there is no inherited deferral backlog.
