# ADR-044: M4-04 Payment & Tokenized-Secret Provider Adapters — Stripe Link Wire Adapter, Scoped Secondary Observer Checkout Interception, Local TLS Relay with NSS CA Injection

- **Status:** Accepted (2026-12-08)
- **Task:** M4-04 — "Implement Payment & Tokenized-Secret Provider Adapters (Stripe Link wallet status & approval flow, Agentcard concurrent CDP checkout interceptor with scoped secondary observer lease, Evervault TLS proxy + NSS `cert9.db` CA injection; zero raw PAN/CVV storage)."
- **Extends:** ADR-037 (approval engine: action-digest bound), ADR-036-family (control lease), PSD §3.2 (Authenticated CDP Gateway), PSD §3.3 (Single CDP Multiplexer, item 4: scoped secondary observer), PSD §3.4 (Split-Plane Egress Proxy), PSD §3.5 (policy-security hosts M4 payment adapters).

## Context

M4-04 names three provider-adjacent capabilities without specifying data models or wire behavior. All three touch the SAME invariant — **zero raw PAN/CVV storage** — and the SAME existing planes: the approval engine (M3-04), the control lease (M2), the CDP multiplexer (M2), and the egress gate (M3). Stripe/Evervault are cloud services requiring customer credentials this repo never hard-codes (ADR-033: secrets live in the vault); therefore the ADAPTERS are built against their documented wire shapes and proven against REAL local endpoints speaking those shapes — the discipline already used for the OIDC mock IdP (ADR-043) and the PG/S3 real-server suites (ADR-041/042).

## Decision

### 1. Stripe Link wallet adapter (`policy-security::payments`) — types prevent PAN, wire is real

- `WalletStatus`/`CheckoutSession` structs carry ONLY non-sensitive identifiers (email, session id, wallet availability, currency, amount-cents) — **the type system makes PAN/CVV storage impossible in the adapter**: no struct field exists for card data, and the request serializer cannot accept one. The `ZeroPan` marker: any payload struct touching payments implements a `redacted_debug()` and the codebase-wide rule (already enforced by the HAR redactor) extends to these types.
- `StripeLinkClient::wallet_status(email)` builds the Link session request (real Stripe wire: form-encoded `POST /v1/link/sessions` with `email`, returning `id` + `wallet_availability`); `create_checkout_session(...)` builds `POST /v1/payment_intents`-shaped metadata. Both hit a configurable base URL, tested against a REAL local axum server speaking Stripe's response shapes (real HTTP round-trip, real status handling).
- **Approval flow plugs into the M3-04 engine**: a wallet checkout produces `AgentAction{ActionKind::Payment, payload}` → `action_digest` (canonical JSON SHA-256) → `ApprovalPolicy` evaluation (`domain_allowed` + `payment_cents` threshold). Tests drive the REAL policy functions end-to-end: allowed domain under threshold auto-grants; over-threshold requires an approval whose digest binds the EXACT payload; a re-played payload with a changed amount invalidates the stored digest.

### 2. Scoped secondary observer lease + Agentcard checkout interceptor (`browser-runtime::cdp`)

- `Controller::SecondaryObserver` is added and `ControlLease` gains a SECOND, INDEPENDENT slot: the observer lease can coexist with the primary (Agent or Human) lease — "concurrent" — but is **read-only by construction**: it can never acquire input rights, never release or steal the primary lease, and viewport lock state is unaffected by it.
- The observer is SCOPED: it may subscribe ONLY to an explicit allow-list of CDP events (checkout interception set: `Fetch.requestPaused`, `Network.requestWillBeSent`, `Network.responseReceived`) and ONLY while a `ObserverScope` names it. Subscription attempts outside the scope return a typed error. Tests assert the three concurrency invariants: (a) observer + agent simultaneously hold leases, (b) observer CANNOT `Input`-class anything nor disturb the primary, (c) out-of-scope event subscription is refused.
- `CheckoutInterceptor` consumes the scoped event stream, matches checkout URL patterns, extracts order metadata (amount/currency via the SAME payment_cents parser as the approval engine), and gates the checkout `Fetch.requestPaused` continuation on the M3-04 approval decision — interception WITHOUT control: it pauses one request and must `continue_request` (or fail the action) within the scope; it never holds input.

### 3. Local TLS relay ("Evervault-style") + NSS `cert9.db` CA injection (`policy-security::tls_relay`, `browser-runtime::profile`)

- `TlsRelay`: a REAL tokio-rustls 0.26 terminating relay. A rcgen 0.14 LOCAL CA is generated once; per-host leaf certificates are issued on demand (SAN-bound, short-lived). Chromium's egress route terminates TLS at the relay, the relay enforces the EXISTING `gate_request`/`gate_ip` policy on the decrypted stream (same policy plane as plain HTTP — no TLS bypass), and forwards upstream. Two hard rules: (a) the relay NEVER persists request/response bodies — a no-passthrough logging rule with Luhn-validated PAN pattern scrubbing for any in-memory inspection (defense in depth: even debug paths cannot hold raw PAN); (b) relay trust is bootstrap-only — Chromium must be configured to trust the LOCAL CA.
- **NSS injection is real**: `cert9.db` is a SQLite database (NSS schema: `certs(nickname, derCert, sslTrust)`); we have rusqlite. `inject_ca_into_nss(profile_dir, der_ca)` opens/creates `cert9.db` with the NSS schema (PKCS#11 trust attributes: `C,C,C` — trusted CA for SSL), inserts/upserts the DER CA row. The test creates a profile dir, runs the injection, REOPENS the DB with rusqlite and asserts the row: nickname matches, DER bytes match the rcgen CA exactly, trust flags exact. TLS trust is proven END TO END: a rustls CLIENT configured with ONLY the NSS-injected CA completes a REAL handshake against the relay for the leaf host, and FAILS against a relay cert signed by a different CA (negative case).
- Honest boundary: outbound "Evervault cloud tokenization" is NOT implemented — the relay is the LOCAL interception + policy + redaction layer; a cloud tokenization backend would be a new provider adapter behind the same `ZeroPan` types (future ADR when credentials exist).

### 4. Test matrix (all real, no stubs)

| Plane | Evidence |
|---|---|
| Stripe wire adapter + approval bridge | real HTTP to a local Stripe-shaped server; digest-bound approvals incl. tamper case |
| Secondary observer concurrency | lease coexistence, input impossibility, scope refusal — 3 typed invariants |
| TLS relay + NSS | real TLS handshake trusting ONLY the NSS-injected CA; negative cross-CA failure; DB row re-read |
| Zero PAN | no struct field for card data (type-level), relay no-logging rule, redacted debug |

## Consequences

- New code only in existing crates (policy-security, browser-runtime) — no new workspace members. Deps already pinned: tokio-rustls 0.26.6, rcgen 0.14.11, rusqlite 0.43, axum 0.8 (dev), reqwest 0.13.5. The rustls CryptoProvider pitfall (ADR-042/memory) applies — reuse `cluster::tls::init_crypto`-style idempotent install.
- CI needs no new services: the relay, Stripe-shaped server, and NSS DB all run in-process/loopback.
