# ADR-036: Domain-Bound Credential Fill Broker, 1Password Adapters, Secrets API (M3-03b)

**Status:** Accepted · **Date:** 2026-12-06 · **Milestone:** M3-03 (part 2 of 2)
**Scope:** `browser-runtime` (cdp/fill_broker), `api-server` (secrets endpoints + boot state), `secrets-vault` (Zeroizing chain, external sources); extends ADR-035

## Context

PSD §3.4's second half: a domain-bound native credential fill broker
(origin-verified focused frame, secrets never returned to Python),
TOTP-backed 2FA already in place, 1Password CLI/Connect import
adapters, and the HTTP surface for secrets management. ADR-035 built
the vault, TOTP, and the canary redaction primitive; this ADR composes
them into the browser plane.

## Decision

### 1. The security argument is the ORDER of operations

`POST /api/v4/sessions/{id}/fill-credential` composes in exactly this
sequence, and the tests assert each step:

1. **Origin from the BROWSER** — `Page.getFrameTree` over a dedicated
   short-lived page gateway discovered from the session's own DevTools
   port. The origin is never taken from the request; `chrome://`,
   `about:blank`, and friends parse as `None` and the fill is refused
   (no web origin ⇒ nothing to bind against).
2. **Binding from the vault** — `Vault::get_for_domain(secret_id,
   origin_host)` enforces the registrable-domain binding (dot-anchored:
   `app.acme.example` passes for `acme.example`; `evil.example` and
   `evilacme.example` fail). A mismatch refuses BEFORE the value ever
   leaves the vault — the refusal path never loads secret material.
3. **Native fill LAST** — optional `Runtime.evaluate` focus
   (`!!document.querySelector(<json-escaped selector>)`, presence
   checked), then `Input.insertText` (ADR-013's IME bridge). The CDP ack
   of insertText IS the delivery confirmation; no DOM read-back exists
   that could bounce the value into this process.

The value never appears in a JS expression, the response body (which
carries only `secretId`/`origin`/`binding`), a log line, or an event
payload. Test evidence: the scripted mock captures CDP params and
asserts the evaluate expression is secret-free while the insertText
params carry the value — proving the value rides exactly the one
sanctioned path.

### 2. Session preconditions are honest refusals

No live session → 404; live session without an attached viewer → 409
"refusing a blind fill" (a fill into an unobserved page is a
semantics gap, not a convenience); honest no-launch mode (no DevTools
port) → 409 "fill unavailable". The broker never touches the viewer's
screencast session — it opens its own page-scoped gateway.

### 3. Zeroizing runs the whole chain (zeroize 1.9 pitfall)

`SecretRecord.value` is now `Zeroizing<Vec<u8>>` (the wipe is owned by
the guard through clones and drops; the manual `Drop` impl is gone),
`Vault::create` accepts `impl Into<Zeroizing<Vec<u8>>>`, and
`get_value`/`get_for_domain` return `Zeroizing` handles. Pitfall
recorded: zeroize 1.9 REMOVED `Zeroizing::into_inner` — code that
unwrap-wrapped a Zeroizing had to be restructured instead. The fill
composition's one sanctioned String copy (`from_utf8_lossy`) is
explicitly `String::zeroize()`d after the insert.

### 4. 1Password adapters: import-only, probed, env-scoped

`ExternalSecretSource` trait with two implementations: `OpCliSource`
(probes `op --version`; fetches via `op read`, stripping exactly the
trailing newline) and `OpConnectSource` (host/token ONLY from
`OP_CONNECT_HOST`/`OP_CONNECT_TOKEN` — a request-supplied Connect
endpoint would be an exfiltration hole; fetches
`GET /v1/vaults/{v}/items/{i}` and extracts the labeled field,
null-valued fields honestly NotFound). Reference grammar is the strict
`op://<vault>/<item>/<field>`, parsed locally. Both are IMPORT-only:
they pull a secret into the local vault once via
`POST /api/v1/secrets/import`; nothing ever hands a value back out.
Probe failures name the reason (missing binary, unsigned-in CLI, unset
env) instead of silently degrading.

### 5. Secrets API is metadata-only on the read side

`GET /api/v1/secrets` (metadata list), `POST /api/v1/secrets`
(create; response is metadata, no value echo), `DELETE
/api/v1/secrets/{id}`, plus the import and fill routes. The vault
handle lives on `ControlPlaneState` (`SecretsHandle`: one lazily-opened
`Arc<Mutex<Vault>>`; the mutex is held only per call — keyring/file I/O
is short and local). Vault-open failures surface as 503 with the vault
error text, never a silent empty list.

### 6. Test infrastructure: `test-mock` feature

The scripted mock CDP was `#[cfg(test)]`-gated inside browser-runtime
(including an inner `#![cfg(test)]` that wiped the whole module).
Cross-crate compose tests need it, so it now compiles under
`#[cfg(any(test, feature = "test-mock"))]` and api-server's
dev-dependencies enable the feature. Pitfall: a feature flag on the
module declaration is not enough while the inner attribute still gates
it.

### 7. Canary surface extension — honest scope note

Canary redaction covers the run-event write path (ADR-035) and the
secrets API never emits values to be redacted. No HAR writer or support
bundle exists in the codebase yet (grep-verified); when those surfaces
land (M3-08 acceptance work), they MUST route through
`storage::redaction::scrub` — recorded in the M3-08 TODO item so the
acceptance gate cannot pass without it.

## Evidence

- browser-runtime `fill_broker`: 3 tests — URL-host parsing incl. IPv6/
  userinfo/port and non-web schemes refused; a full origin→focus→fill
  choreography over a REAL gateway + scripted mock with captured params
  proving secret-free JS and param-only value delivery; honest protocol
  error on a frameless response.
- api-server `secrets`: 3 tests — binding mismatch refuses (refusal
  message asserted, value never loaded), happy-path compose with
  captured evaluate/insertText params and a response-body no-leak
  assertion, kind validation over HTTP shapes.
- secrets-vault: 28 tests (23 from ADR-035 + 5 external-source tests:
  strict op:// grammar, Connect field extraction from a real item shape
  incl. null OTP field, CLI probe naming the missing binary, env
  absence naming the missing var, source registry mapping).
- Parallel-test hygiene: vault test scopes derive from a uuid-suffixed
  file stem — the keyring stores one whole-blob entry per scope, so a
  fixed name would make concurrent tests overwrite each other (caught
  by CI-style parallel execution, documented in code).

## Alternatives considered

- Fill via `Runtime.evaluate` typing the value into
  `element.value = "..."`: puts the secret into a JS string (visible to
  page scripts, devtools, and any error reporting) — refused.
- Fill via `DOM.setFieldValue`: non-standard/deprecated surface with
  inconsistent Chromium support; `Input.insertText` is the same IME
  bridge the human path already trusts (ADR-013).
- Request-supplied origin ("fill for https://acme.example"): turns the
  broker into an exfiltration oracle for any host the caller names —
  the origin MUST come from the browser's own frame tree.

## References

- `crates/browser-runtime/src/cdp/fill_broker.rs`
- `crates/api-server/src/secrets.rs`, `crates/api-server/src/queries.rs` (state + router)
- `crates/secrets-vault/src/external.rs`, `crates/secrets-vault/src/record.rs`, `crates/secrets-vault/src/vault.rs`
- ADR-035 (vault + canary), ADR-013 (IME text bridge), ADR-021 (page-scoped gateway)
