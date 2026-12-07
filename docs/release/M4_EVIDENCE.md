# Milestone 4 Acceptance Evidence (grows across M4 tasks; M4-06 is the final release gate)

- **Verified at:** 2026-12-07 on the M4-01 commit — every claim below
  is a NAMED, green test on `main` run against REAL servers. The e2e
  found three real wire-protocol bugs (S3 identity schema, canonical
  URI for bucket-query ops, empty-prefix query normalization) that the
  oracle unit test could not see — this is exactly why real-server
  tests exist; each fix is driven by the observed server error.
- **Result:** cargo test --workspace **420 passed / 0 failed** (+14 vs
  M3), pytest 96/0, ruff clean, clippy `-D warnings` = 0, `agent_status
  --strict` PASS; CI gains the `storage-backends` job (real PostgreSQL
  service + real SeaweedFS S3 server). HONESTY NOTE: the first CI run
  failed on `error deserializing column 5` — the parity suite
  reproduces it locally and the BIGINT fix is driven by that failure,
  not patched around; the suite also caught an invented
  `created→queued` transition edge before it could ship.
- **ADR:** [0041-storage-pg-and-s3-artifact-adapters.md](../adr/0041-storage-pg-and-s3-artifact-adapters.md)

## M4-01: PostgreSQL storage adapter + S3/MinIO artifact store

### 1. `storage-pg` — durable core on REAL PostgreSQL (ADR-041 §1/§2)

New crate; the SQLite desktop path gains zero dependencies. Sync
facade over one `tokio-postgres::Client` (Mutex + private runtime,
connection driver spawned); the same `RunRow`/`Created<T>`/`StorageError`
shapes; the same semantics. Parity suite
(`crates/storage-pg/tests/pg_parity.rs`) runs against a REAL embedded
PostgreSQL 16 (`scripts/dev_pg.py`, pgserver wheel; CI runs it against
the `postgres:16` service) and prints an honest
`SKIPPED (no LBAP_TEST_PG_URL)` without one:

| Property | Named evidence |
|---|---|
| Migrations idempotent; re-run applies NOTHING; every embedded migration recorded in `schema_migrations` | `migration_is_idempotent_and_records_versions` |
| PG DDL = semantic equivalent of SQLite 0001/0002 (+model/task/skills folded in); flags are BIGINT not INTEGER — SQLite INTEGER is 64-bit, PG int4 refuses i64 FromSql (caught live by the suite as "error deserializing column 5") | `storage-pg/src/schema.rs` |
| **Create-or-get parity**: first insert `created: true`; duplicate (project_id, idempotency_key) returns the EXISTING row with `created: false` (ON CONFLICT DO NOTHING = INSERT OR IGNORE) | `create_or_get_and_transitions_parity` |
| **Graph-checked transitions parity**: the PSD §4 walk `created→validating→queued` legal on both engines; `queued→queued` refused on both; terminal `queued→cancelled` flips `is_done` on both; `created→completed` refused (never connected). NOTE: the parity suite CAUGHT a wrong assumption — there is no `created→queued` edge (SQLite refused it); the suite is the graph's second witness | `create_or_get_and_transitions_parity` |
| Independent result setters: model/task/final_result/structured_output/judgement/usage roundtrip; `is_successful` stays None until the judge rules and NEVER collapses into run_status | `result_setters_and_skills_parity` |
| Skills column roundtrip via direct column read (RunRow carries no skills field — same shape as SQLite) | `result_setters_and_skills_parity` |
| **Canary scrub reaches PostgreSQL**: redactor installed → append a payload containing the canary → the DURABLE column bytes (read via direct SELECT, the forensic export view) contain `[REDACTED:lbap-canary]` and ZERO canary occurrences; clean payloads pass through; sequences increment per run | `event_stream_parity_and_canary_scrub_reaches_pg` |
| **ZDR purge parity**: events + row deleted, `VACUUM ANALYZE` runs (one statement per simple-query message — PG wraps a multi-statement batch in one implicit transaction and VACUUM refuses it; caught live by the suite), the purged idempotency key frees its slot on re-create | `zdr_purge_parity` |
| List: limit clamps (1..=500), project scoping filters | `list_scoping_and_limit_parity` |

### 2. `artifacts-s3` — S3/MinIO-compatible artifact store (ADR-041 §1)

Hand-rolled AWS Signature V4 over the workspace's existing
`reqwest`(blocking, rustls) + `sha2` + `hmac` + `hex`; no aws-sdk.
Path-style addressing, fixed region, std-only timestamp (civil-date
algorithm pinned by unit test). Unit tests pin the signer against an
INDEPENDENT cross-implementation oracle — `scripts/sigv4_oracle.py`
computes the expected canonical request / string-to-sign / signature
from the AWS spec in Python; the Rust test asserts byte-identical
output. E2E tests run against a REAL S3 server (SeaweedFS 3.96 pinned
release, booted by `scripts/dev_s3.py` with an `-s3.config` identity;
MinIO is the deployment target — same REST surface), where the SERVER
itself validates every signature:

| Property | Named evidence |
|---|---|
| **SigV4 = independent Python oracle** (canonical request, signed header set, derived key chain, final signature for a fixed scenario) | `sigv4_matches_the_independent_python_oracle` |
| Signing key derivation stable per date, separated per date and region | `signing_key_derivation_is_stable_per_date_and_region` |
| URI encoding per AWS rules; bucket names fail closed (length/charset/edges); civil-date algorithm matches python-computed days (20794/19782/1796601600) | `uri_encoding_follows_aws_rules`, `bucket_validation_fails_closed`, `civil_days_matches_known_dates` |
| ListObjectsV2 key extraction | `list_parser_pulls_keys` |
| **REAL-server roundtrip**: put → get byte-for-byte (digest metadata verified on read — a wrong meta would fail the GET), HEAD reports exact size, absent key → None, prefix list scopes, overwrite replaces, delete idempotent | `seaweedfs_e2e.rs::artifact_roundtrip_head_list_delete_against_real_s3` |
| **REAL-server auth**: wrong credentials → HTTP 403 from the server's own SigV4 validation; the server's ACCEPTANCE of every request in the roundtrip test is itself a full server-side SigV4 validation | `seaweedfs_e2e.rs::wrong_credentials_are_refused_on_the_wire` |
| Canonical URI is byte-identical to the sent path (bucket-query ops `/{bucket}` without trailing slash, key-less PUT `/{bucket}/`, objects `/{bucket}/{key}`) — a mismatch = SignatureDoesNotMatch on the wire, caught live | `sign_at` canonical-URI branch, exercised by both e2e tests |
| ListObjectsV2 query is signed byte-identical to what the URL carries (empty `prefix=` omitted — HTTP stacks normalize it away) | `S3ArtifactStore::list` query construction |

### 3. Desktop stays clean (ADR-041 §1)

- `storage` crate's dependency set unchanged; no desktop binary
  references `storage-pg` or `artifacts-s3` (verified: they appear in
  no desktop call path — the M4-02 coordinator opts in).
- New workspace deps (ADR-010 family, versions verified live on
  crates.io 2026-12-07): `tokio-postgres 0.7.19`, `hex 0.4.3`.
- `scripts/dev_pg.py` / `scripts/dev_s3.py` are dev-only harnesses;
  both adapters skip honestly without their servers.

### 4. Honest scope boundary (ADR-041 §4)

Parity covers `runs` + `run_events` + `schema_migrations` — the tables
the M4-02 cluster coordinator actually reads first. Profiles,
workflows, approvals, teams keep SQLite/FS storage until their PG
adapters have real callers. The SigV4 client implements exactly the
surface the artifact contract needs (PUT/GET/HEAD/DELETE/LIST +
bucket create); multipart upload and presigned URLs are future work
when a caller needs them.
