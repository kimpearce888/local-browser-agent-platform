# Compatibility Report: browser-use-sdk 3.12.1 ↔ LBAP /api/v4 (M2-03)

**Date:** 2026-12-05 · **SDK:** `browser-use-sdk==3.12.1` (real PyPI package, pydantic-validated v4 client)
**Server:** LBAP `lbap-api-server` binary, `main @ M2-03`, loopback port, isolated data root
**Method:** `scripts/sdk_compat_harness.py` spawns the real server, points the real SDK at
`http://127.0.0.1:<port>/api/v4` via `base_url`, and drives every v4 method that exists in
the SDK's 3.12.1 surface. Machine-readable matrix: `docs/compat/sdk-matrix-latest.json`.

## Result

| Result | Count |
|---|---|
| PASS (SDK pydantic models validated the response) | **49** |
| EXPECTED-FAIL (declared local gap, HTTP status as planned) | **2** |
| FAIL (surprise incompatibility) | **0** |

(Counts always mirror `docs/compat/sdk-matrix-latest.json` — the
machine-readable matrix the harness regenerates; the M7-09 parity
refresh re-ran the harness at 49 PASS / 2 EXPECTED-FAIL.)

Every group the SDK exposes — `workspaces`, `runs`, `sessions`, `browsers`,
`profiles`, `extensions`, `integrations` — passes end-to-end against the
durable stores, including `runs.wait_for_event("run.cancelled")` polling
against real appended events and the full `workspaces.upload` presign+PUT
flow.

## Real incompatibilities the harness caught and this milestone fixed

The point of M2-03 was to find exactly these. Each was fixed in the
facade in the same commit, never by loosening the SDK side:

1. **Workspace upload is a presign flow, not multipart.** The SDK POSTs
   JSON `{files: [{name, contentType, size}], allowOverrides}` and then
   PUTs bytes to each `uploadUrl`. M2-02 had implemented multipart. The
   facade now speaks the JSON presign contract: item ids are registered
   immediately (so they can be attached to runs), bytes land through a
   LBAP-local PUT transport
   (`PUT /api/v4/workspaces/{id}/files/object/{stored_name}`), the byte
   count is checked against the presigned size, and the real size +
   SHA-256 pin the row. Re-presigning an existing path updates the
   pending row in place; `allowOverrides=false` answers 409.
2. **`POST /runs/{id}/cancel` returns a full `RunSummary`** — the SDK
   validates it; a `{id, status}` stub failed with 13 missing fields.
3. **`BrowserSessionView.metadata` is a string→string map** for the SDK
   (`dict[str, str]`): browser settings persist as `"true"`/`"false"`
   strings and decimal dims, not JSON booleans.
4. **`GET /integrations/categories` returns a list of category id
   strings**, not provider-grouping objects.
5. **Run events need the SDK's exact wire form** (`{runId, id, ts, type,
   data}` with dot-form types) plus `after`-cursor filtering and
   `nextAfter`/`hasMore`, so `wait_for_event` can poll for
   `run.completed` / `run.failed` / `run.cancelled`. The API layer now
   appends the events it causes (`run.created`, `run.state_changed` with
   the terminal target) — workers append their own later.
6. **Session delete/purge cascade** must be FK-safe: message rows, then
   runs (ZDR purge), then the session row; purge also removes the
   workspace files.
7. **`GET /sessions/{id}/share` answers JSON `null`** when never shared
   (SDK maps it to `None`, per `SessionShareInfo | null`).
8. **`runs.list` honors the `sessionId` filter**; `runs.create`
   resolves `attachedFileIds` against workspace files and reports
   unknown ids in `missingFileIds`.

## Declared local gaps (honest boundaries, not failures)

| SDK call | LBAP answer | Reason |
|---|---|---|
| `sessions.create_share` | 501 + `plannedMilestone: M2-07` | expiring revocable capability URLs are M2-07 |
| `sessions.update_share` | 501 + `plannedMilestone: M2-07` | same |
| `integrations.authorize` | 501 + `plannedMilestone: M3` | provider OAuth needs an outbound identity; local-only mode has none |
| `integrations.disconnect` | 409 `provider is not connected` | true local state: nothing is ever connected |

## Reproduce

```bash
cargo build -p api-server --bin lbap-api-server
python3 scripts/sdk_compat_harness.py   # exit 0 ⇔ no surprise incompatibilities
```

The harness requires `pip install browser-use-sdk==3.12.1`; it records the
matrix to `docs/compat/sdk-matrix-latest.json` and fails the run if any
method result is a plain FAIL (declared gaps must stay EXPECTED-FAIL).

## Matrix (M7-09 rerun, 2026-12-09 — ServerMeta v1.0)

Harness: `scripts/sdk_compat_harness.py` vs `browser-use-sdk==3.12.1`
(live HTTP against a freshly booted `lbap-api-server`).

Summary: **49 PASS · 2 EXPECTED-FAIL (declared gaps) · 0 FAIL**.

Declared gaps (honest, still local-only):
1. `share create/update -> 501` (M2-07 — shares remain a local boundary).
2. `browser proxy update -> 501` (M2-06 — proxies are launch-time in the
   v4 facade; per-session rotation is the chain endpoint instead).

M7-06 changes reflected: `integrations.authorize` on an unconfigured
provider is now **400 with the exact missing env vars** (was 501);
`integrations.disconnect` with nothing connected is **404** (was 409);
`integrations.status` returns `is_connected` (SDK-validated) alongside
the camelCase UI alias.

Full result matrix: `docs/compat/sdk-matrix-latest.json`.
