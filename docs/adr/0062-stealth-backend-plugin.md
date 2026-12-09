# ADR-062: Stealth Backend Plugin Interface (M7-07)

## Context
Sessions needed a coherent fingerprint (locale/timezone/viewport/screen/UA)
and a plugin path for user-supplied stealth binaries — without ever lying
about what actually runs.

## Decision
- **`policy-security::stealth::StealthBackend`** resolves from env
  (`LBAP_STEALTH_BACKEND=stock|patched|external`, `LBAP_STEALTH_BINARY`,
  `LBAP_STEALTH_LOCALE/_TIMEZONE/_VIEWPORT/_SCREEN`).
- **Coherent profile only**: viewport must fit inside the screen (an
  incoherent override is REFUSED), locale pairs with the timezone
  (en-US + UTC default), and stock Chromium keeps its TRUE user agent —
  overriding it would be a lie. `FingerprintProfile::from_env` refuses
  out-of-screen viewports instead of adopting them.
- **Honest resolution**: `patched`/`external` with a missing or
  non-executable binary resolves to STOCK with an explicit note
  ("stealth INACTIVE") — never a silent fallback dressed up as the
  plugin. `/api/v4/stealth` exposes kind/origin/binaryPath/fingerprint/
  capabilities + the `honestNote` ("stock Chromium is a coherent-profile
  browser, not a stealth fork"); stock capabilities include
  `no-stealth-patches`; user-supplied binaries carry
  `capabilities-unverified-by-lbap`.
- **Real launch effects** (supervisor): a patched/external binary
  REPLACES the executable; stock gains `--lang` + child env
  `TZ=<timezone>`, `LANG=<locale>.UTF-8`. Patched/external may receive
  the profile UA only when configured.

## Rejected
- Spoofing the UA on stock Chromium (the true version is the honest one).
- Per-field randomized fingerprints (contradictory surfaces leak).
- CDP-level stealth injection (out of scope; the plugin binary owns its
  own patches and LBAP does not verify third-party capabilities).

## Verification
- Unit 7-0: coherence, honest stock descriptor, missing-binary
  INACTIVE note, executable-binary resolution, real args/env, viewport
  coherence refusal, dimension parsing.
- REAL e2e: `/api/v4/stealth` returns stock/no-stealth-patches/honestNote;
  the full 5-leg suite stays green (OAuth, webhooks, HAR, recording,
  proxy, extensions).
