# ADR-054: Serial Lock Around Approval-Policy Env Tests

- **Status:** Accepted (2026-12-08)
- **Task:** M6-03 — the second CI failure of the day: `grant_consume_
  flow_is_digest_bound_and_single_use` failed on CI with
  `decision: "auto"` for an over-threshold payment (19999 cents must
  be `requires_approval`).
- **Extends:** ADR-044 §1 (the env-driven approval policy surface:
  `LBAP_MAX_AUTO_PAYMENT_CENTS`, `LBAP_APPROVAL_ALLOW_DOMAINS`),
  ADR-053 (same CI-stability theme).

## Context

`policy_of()` reads PROCESS-GLOBAL environment variables on every
approval request — that is the operator surface (change the payment
threshold without a rebuild). Cargo runs the tests of one module on
parallel threads, and one of them (`auto_decisions_are_recorded_
without_blocking`) sets `LBAP_MAX_AUTO_PAYMENT_CENTS=1000000` +
`LBAP_APPROVAL_ALLOW_DOMAINS=acme.example` (suffix-anchored, so it
matches `pay.acme.example` too), asserts, then removes both.

Any other approval test that asserts the DEFAULT policy posture can
read the env INSIDE that window: the over-threshold payment becomes
under-threshold AND on-domain -> `auto`. Local runs passed because
the interleaving is rare; the CI run hit it. The same race is the
likely cause of the one-off local flake noted during the M5-05 gate.

## Decision

A module-level `tokio::sync::Mutex` (`ENV_SERIAL`) serializes the two
affected tests: the env-widening test holds the lock across its whole
set -> assert -> remove span; the default-posture test holds it for
its whole body. tokio's async-aware Mutex is required (clippy forbids
a std `MutexGuard` across an await, and on a single-thread runtime a
std guard would deadlock — the existing "nested Mutex = deadlock"
pitfall in the same codebase).

## Consequences

- The env surface (`policy_of`) is UNCHANGED product behavior; only
  the tests gained determinism.
- Any FUTURE approval test must either take `ENV_SERIAL` (if it
  asserts the default posture or widens the env) or assert only
  env-independent invariants.
- The full approval suite is still fast (33 tests, ~0.2 s); the lock
  serializes only these two.
