# ADR-024: Live SDK Compatibility Gate (browser-use-sdk vs /api/v4, M2-03)

**Status:** Accepted · **Date:** 2026-12-05 · **Milestone:** M2-03
**Complements:** ADR-023 (the facade it tests)

## Context

M2-02 built the Cloud V4 facade and verified it against the vendored
OpenAPI with our own schema validator. But the actual consumer of this
surface is the REAL `browser-use-sdk` Python package, whose pydantic v4
models (aliased fields, UUID types, aware datetimes, required-key
strictness, response model validation on every call) and client behavior
(presign upload flow, `wait_for_event` polling, idempotent retries) are
the true contract. TODO M2-03 demands running that SDK directly against
`http://127.0.0.1:<port>/api/v4` and recording an exact compatibility
report.

## Decision

### 1. The live harness is the gate, and it is committed

`scripts/sdk_compat_harness.py` spawns the real `lbap-api-server` binary
on a loopback port with an isolated `LBAP_DATA_DIR`, constructs the real
`browser_use_sdk.v4.client.BrowserUse` with `base_url` pointed at the
server, and drives every v4 method the SDK exposes. Results are recorded
per method as PASS / EXPECTED-FAIL / FAIL; the run exits non-zero if any
plain FAIL appears, and writes `docs/compat/sdk-matrix-latest.json` plus
the human report `docs/compat/browser-use-sdk-3.12.1-vs-lbap-v4.md`.
Committed so any agent can re-run the gate in one command.

### 2. EXPECTED-FAIL is a declared contract, not an escape hatch

Only methods whose gap is an ADR-023 honesty boundary may be marked
EXPECTED-FAIL (share → 501/M2-07, proxy update → 501/M2-06, authorize →
501/M3, disconnect-without-connection → 409). The harness asserts the
exact HTTP status; if LBAP ever answers differently — or a declared gap
silently starts succeeding — the harness fails. Everything else must
PASS with the SDK's pydantic models accepting the response.

### 3. Facade-side findings are fixed in the facade

The live run surfaced eight real incompatibilities the schema-level tests
had not (presign upload flow, full-RunSummary cancel responses, string
metadata maps, categories-as-strings, event wire form + terminal types,
FK-safe session cascade, share-null semantics, attachment resolution).
All were fixed server-side in this milestone; the SDK side was never
patched, stubbed, or wrapped.

### 4. The presign transport is LBAP-local and documented

Cloud presign returns S3 URLs; LBAP has no S3 and will not fake one. The
`uploadUrl` therefore targets a LBAP-local route
(`PUT /api/v4/workspaces/{id}/files/object/{stored_name}`) — the third
documented local extension alongside `files/download` and `feedback`.
Contract semantics are preserved exactly: absolute URL, byte-count
verification against the presigned size, stable item id usable in
`attachedFileIds`, `willOverride` flagging. This is the honest local
analog of an object store: same flow, our own storage.

### 5. Events the API causes are recorded by the API

`wait_for_event` needs real events to poll. The API layer appends
`run.created` on create and `run.state_changed` (with the terminal
target) on cancel — durable, in the same run event log workers use.
The v4 type mapping (`run.created` / `run.completed` / `run.failed` /
`run.cancelled` / dotted kinds) lives in the facade; the PSD event log
keeps its own kinds untouched.

## Consequences

- M2-04+ features (worker attach, browser runtime, extensions review)
  inherit a gate: any wire change must keep the harness green, and new
  declared gaps must be added to its EXPECTED-FAIL table explicitly.
- The harness depends on the SDK version (3.12.1 pinned in the report);
  a future SDK bump re-runs the gate and updates the report in the same
  commit.
- `runs.wait_for_event` polling traffic is real loopback HTTP; interval
  defaults keep the harness under a few seconds.

## References

- `scripts/sdk_compat_harness.py` (the gate)
- `docs/compat/browser-use-sdk-3.12.1-vs-lbap-v4.md` (the report)
- `docs/compat/sdk-matrix-latest.json` (the machine matrix)
- ADR-023 (facade + honesty boundaries)
