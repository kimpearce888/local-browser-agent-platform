# ADR-035: Secrets Vault, TOTP, and Canary Redaction (M3-03a)

**Status:** Accepted · **Date:** 2026-12-06 · **Milestone:** M3-03 (part 1 of 2)
**Scope:** new `crates/secrets-vault`, `storage` (redaction hook + `default_data_root`), `api-server` (boot wiring)

## Context

PSD §3.4 requires an OS-keyring-first secrets vault with an encrypted
fallback, domain-bound credential handling, TOTP/2FA, and canary
redaction across DB/logs/events/HAR/support bundles. M3-03 is split into
two atomic turns: **this ADR covers the secrets plane itself** (vault +
TOTP + canary redaction + the first durable-surface integration); the
domain-bound fill broker (origin-verified focused frame, secrets never
returned to Python) and the 1Password adapter land with M3-03b (ADR-036).

## Decision

### 1. Backend selection is probed, never assumed

`Vault::open` probes the OS keyring (kernel keyutils via `keyring`
`linux-native` — no dbus, works headless) with a REAL set/get/delete
round-trip on a dedicated probe entry; only a passing probe selects the
keyring. Otherwise the encrypted file fallback runs — and REQUIRES a
non-empty `LBAP_VAULT_PASSPHRASE`: a vault silently keyed with a known
value is theater, so absence is the honest error `PassphraseRequired`.
The chosen backend is surfaced by `describe()` for diagnostics and the
support bundle. Keyring scope derives from the vault file stem (no
shared `default` entry accumulating everything); `A missing entry IS the
empty vault` so first-create never hits NotFound.

### 2. File format: one AEAD blob, fresh salt every write

`MAGIC(8) "LBAPVLT1" | version(1) | salt(16) | nonce(24) | XChaCha20-
Poly1305(AEAD, aad=MAGIC)` over a JSON record map. Key = Argon2id at the
OWASP baseline (19 MiB, t=2, p=1, 32-byte output). Fresh salt AND nonce
per save (test-asserted: ciphertexts differ entirely between saves).
Writes are temp+rename with `sync_all` — no partial vault ever exists.
Tampering, wrong passphrase (AuthFailed), bad magic, and bad version are
distinct honest errors, each test-proven.

### 3. Secret values: zeroized, never rendered, never serialized

`SecretRecord` holds the value as a `Vec<u8>` zeroized on drop; `Debug`
prints `[REDACTED]`; the metadata API (`SecretMetadata`) carries no value
by construction (test-asserted over JSON). `get_for_domain(id, host)`
enforces registrable-domain binding (exact host or dot-anchored subdomain;
`evilacme.example` ≠ `acme.example`) — the primitive the M3-03b fill
broker will call instead of handing values to Python.

### 4. TOTP: RFC 6238 with source-disciplined vectors

SHA-1 + SHA-256, 6/8 digits, own RFC 4648 base32 decoder (the `base32`
crate silently truncates unpadded input that is not a multiple of 8 —
exactly the shape real TOTP seeds arrive in). The RFC 6238 B.2 SHA-256
column contains transcription errata for T ≥ 1111111111; the tests use
values computed independently with Python's stdlib HMAC and document the
divergence inline (the RFC column agrees for T = 59 and 1111111109, and
the SHA-1 column agrees everywhere). SHA-512 is refused with an honest
error (authenticator parity is not required for the narrow bridge).

### 5. Canary redaction: one primitive, installed at boot, enforced at the write path

`CanaryRedactor` (longest-match-first scrubbing, replacement
`[REDACTED:lbap-canary]`, hit counter that records leak ATTEMPTS even
when nothing persists). `storage::redaction` holds the process-global
slot (the canary is a per-deployment property, set once at boot); the
run-event write path (`EventStore::append_for_run` → `append_inner`)
scrubs every payload BEFORE it becomes durable. Boot wiring lives in
`api-server::canary_boot`: open vault → get-or-create `deployment-canary`
(random 24-byte hex) → install; failures print a LOUD warning naming the
reason (a missing boundary must be visible, not silently absorbed).
Logs/HAR/support-bundle surfaces route through the same
`install`/`scrub` pair as they land (M3-03b, M3-08).

### 6. Dependency verification discipline (pitfall: version pins)

`hmac 0.13.1` does not exist (0.13.0), `sha1` is its own crate (not in
`sha2`), `argon2`/`chacha20poly1305` 0.6/0.11 dropped the `std` feature,
`getrandom` 0.4 exposes `getrandom::fill` (no `OsRng` re-export), and
`keyring` 3 renames `delete_password` → `delete_credential` — every one
of these was caught by compiling against the real index, not by memory.

## Evidence

- `secrets-vault`: 23 unit tests — vault lifecycle value-free metadata,
  domain-bound refusals (sibling + lookalike), keyring REAL round-trip
  (honestly skipped-with-reason when the backend is absent), file-vault
  round-trip/fresh-salt/tamper/magic/version/empty-passphrase, TOTP RFC
  vectors (SHA-1 all five RFC values; SHA-256 six values incl. the
  erratum documentation), base32 messiness, canary longest-match and
  hit counting.
- `storage` e2e (`tests/redaction_e2e.rs`): canary in an event payload
  NEVER reaches the durable SQLite file — asserted at BYTE level over
  both the DB file and the WAL, plus the read API returns the marker and
  the hit counter logs the attempt.
- `api-server` boot test: get-or-create canary, idempotent re-boot (no
  duplicate records), global redactor active immediately.

## Alternatives considered

- age-encrypted file (already a dependency): age excels at
  human-passphrase files but brings an interactive identity model; the
  raw AEAD + Argon2id composition is smaller, has no interactive
  failure modes, and matches the PSD-named primitives exactly.
- SQLite-level encryption (SEE/SQLCipher): encrypts storage but not the
  event path's JSON serialization; the canary discipline covers ALL
  durable surfaces uniformly and is testable byte-level.

## References

- `crates/secrets-vault/src/{vault,file_vault,keyring_store,record,totp,canary,error}.rs`
- `crates/storage/src/redaction.rs`, `crates/storage/src/events.rs`, `crates/storage/tests/redaction_e2e.rs`
- `crates/api-server/src/canary_boot.rs`
- RFC 6238 + rfc-editor errata (SHA-256 vector divergence documented in tests)
