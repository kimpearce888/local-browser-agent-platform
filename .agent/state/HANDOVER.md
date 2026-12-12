## HOSTILE AUDIT TURN 6 — AUDIT FULLY GREEN (65/65, EXIT 0); gates 9/10 with ONE known-flaky test
**Audit 51 (/tmp/audit-run51.log): AUDIT_EXIT=0 — 65/65 checks, zero console errors, zero page
errors, zero unexpected 4xx/5xx.** Evidence committed: audit_data.json + the 10 distinct PNGs.

**Fixed this turn (all pushed):**
1. Share capability URLs bypass the API-key gate (the token IS the credential; revoked -> route's 404).
2. Recordings video playback under auth: <video src> can't send headers — the UI appends ?key= and
   the gate accepts it ONLY on the recordings video path.
3. Orphan sweep: re-snapshot AFTER the kill + self-match guard (the invoking bash wrapper's cmdline
   embeds the M8_CHROMIUM path — run 49's lone "survivor" was our own wrapper).
4. viewer.rs lints (unreachable arm, unused params), recording.rs test initializer (source_session),
   THIRD_PARTY_NOTICES regenerated (393 pkgs), SBOM floor >=350 (guards truncation, not a count).
5. README hero -> FINAL_ACCEPTANCE_AUDIT.md + 04-agent-session-files.png.

**The ONE remaining gate: `cargo test --workspace` is FLAKY** —
`cdp::multiplexer::tests::slow_subscriber_lags_honestly_while_acks_continue` (multiplexer.rs:715)
panicked in battery round 3 but PASSED in round 2: the Lagged(2) assert races the broadcast pump
under load (suite finished 27.8s). Standalone reruns pass. NEXT TURN:
1. Make that test load-tolerant: replace the fixed 2-3s recv deadlines with a barrier() sync BEFORE
   the lag assert (the comment already says "sync with the mock" — extend it to cover the recv step),
   or retry the Lagged(2) match a few times with backoff.
2. Fix scripts/run_gates_battery.sh roll-up: it counts EVERY historical line (tee -a appends across
   runs — round 3 showed cargo-clippy twice). Dedupe by gate keeping the LAST result per gate.
3. Battery round 4 -> 10/10 -> python3 scripts/gen_final_acceptance_doc.py -> verify 10 inline PNGs
   -> commit + push -> `python3 scripts/git_sync.py --tag v2.0.0-verified` -> CI check -> banner.
**Env:** rustup minimal + `cd ui && npm install && npm run build` after every sandbox reset;
audit: M8_CHROMIUM=/home/z/.cache/ms-playwright/chromium-1200/chrome-linux64/chrome
python3 tests/e2e/final_acceptance_audit.py (~8 min, exit 0 expected).
