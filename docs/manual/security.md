# LBAP Manual: Security

The security posture in one sentence: the agent runs in a browser it
cannot escape, behind an egress policy it cannot bypass, spending
nothing a human has not either allow-listed or explicitly granted —
and every one of those statements is a TEST, not a promise.

## Split sandbox

- Chromium runs with its OWN native sandbox enabled — the platform
  never launches `--no-sandbox` in restricted mode. The Python worker
  runs in an independent sandbox: read-only Python runtime, writable
  session workspace only, private `/tmp`, and ZERO access to the
  Chromium `user_data_dir`, `$HOME`, `~/.ssh`, or host keyring sockets.
- On Ubuntu 24.04 with `apparmor_restrict_unprivileged_userns=1` the
  platform detects the restriction and uses the rootless-container
  route when available — an honest downgrade path, never a silent one.
- Process ownership is tree-wide: `stop` kills all descendants
  (process groups on Linux, Job Objects on Windows) and verifies exit
  before releasing the profile lease, so no orphaned renderer survives
  a stop.

## Split-plane egress proxy

Both Chromium and the Python worker route through ONE authenticated
host-side proxy:

- Per-session domain/CIDR policies; deny by default.
- DNS is resolved immediately before `connect()` and the resolved IP
  is re-checked — loopback, RFC1918, CGNAT, link-local, multicast,
  unspecified, IPv4-mapped IPv6, and cloud-metadata addresses are
  blocked unless an admin explicitly whitelisted them (this is the
  SSRF fence).
- LLM traffic is bridged ONLY to explicitly configured inference
  routes (LM Studio/Ollama/Unsloth); admin routes (model
  download/unload) are not reachable from untrusted Python.

The M4 TLS relay (ADR-044) extends the SAME policy plane to encrypted
traffic: a local CA terminates TLS, the decrypted stream passes the
same deny-list gate, and the relay never persists bodies — a
Luhn-valid PAN scrubber guards even the in-memory inspection path.

## Approvals: digest-bound, single-use, fail-closed

Every risky action (navigate, form-submit, download, payment) is
evaluated by the approval engine against the operator's policy:

- Payments need TWO gates: the target host on
  `LBAP_APPROVAL_ALLOW_DOMAINS` AND the amount under
  `LBAP_MAX_AUTO_PAYMENT_CENTS`. A missing amount or unparseable
  target is a refusal, never an auto-run.
- Grants bind the EXACT canonical-JSON digest (SHA-256) of the action
  payload. Change one cent and the grant no longer matches; workflow
  resume enforces this at the gate (`DigestMismatch` is a typed
  error), and grants are single-use.
- A hash-chained audit log records every decision; re-hashing the
  chain detects tampering.

## Payments: zero raw PAN/CVV — by construction

The payment types (`WalletStatus`, `CheckoutIntent`) have NO field
that could hold card data; the runtime test proves no 13–19-digit run
or `card_number`/`cvv` token appears in any serialized payment type or
its Debug output. The Stripe adapter sends identifiers only, and the
TLS relay's scrubber means even an accidental log line cannot carry a
valid card number. Honest boundary: the wire shapes are the adapter's
own contract proven against a local Stripe-shaped server; live-Stripe
fidelity requires credentials from the vault (ADR-033).

## Scoped tokens and the observer

Capability tokens are scoped at the CDP gateway: an agent token
cannot send multiplexer-owned screencast methods; a viewer token can
only insert text; the M4 secondary observer token can send NOTHING —
it only receives the event fan-out it is scoped for. The control
lease is exclusive (agent XOR human) with an independent, read-only
observer slot that can never free or steer the primary.

## Secrets, HAR, and recordings

- Secrets live in the vault (separate store), are referenced by id,
  and are filled via the fill broker — never inlined into prompts or
  logs.
- HAR 1.2 collection redacts `Authorization`, `Cookie`,
  `Set-Cookie`, `Proxy-Authorization`, and secret canary values before
  persistence.
- Profile snapshots strip caches (`Code Cache`, `GPUCache`,
  `ShaderCache`, `Service Worker/CacheStorage`, `Crashpad`) before
  compression/encryption.

## Trust bootstrap for the local CA

The TLS relay's CA is injected into the Chromium profile's NSS
`cert9.db` with the REAL NSS schema and PKCS#11 trust constants —
trusted-delegator for server/client auth, code signing, and email. It
is LOCAL-only: the negative test proves a client trusting a different
CA cannot even handshake, and the relay will not trust anything the
injection did not write.
