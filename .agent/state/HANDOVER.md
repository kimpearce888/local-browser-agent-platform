## HOSTILE AUDIT TURN 5 — 60/65; 5 checks left: share capability-URL auth + audit orphan sweep
**Audit 47 (log /tmp/audit-run47.log): 60 PASS / 5 FAIL of 65 total** — the S5 fill now survives
the post-takeover refresh (reload + whichever composer is mounted), so the WHOLE battery runs to
the end for the first time. The email proof is GREEN via the takeover protocol's insert_text path
(Input.insertText at the caret — per-char key emulation silently dropped "."/@ symbols; runs 44-46).

**The 5 remaining FAILs + their fixes (NEXT TURN):**
1. S5-share 401 x3 — REAL PRODUCT REGRESSION: the share capability URL must serve WITHOUT the
   X-Browser-Use-API-Key header (M11-01's lean auth now 401s it in a separate context). Fix the
   share route in the api-server (capability token IS the credential; only /api/v4/* needs the key).
   Then: revoked share -> 404 (currently 401 because auth rejects BEFORE the revoke check).
2. S8-orphan x2 — the audit's finally terminates the server but its chrome/host_worker children
   survive (alive=1 chrome, 4 workers). Fix the audit's finally: pkill -f chrome-linux64/chrome +
   pkill -f host_worker BEFORE the orphan count (the boot sweep does this; the EXIT sweep doesn't).

**Pushed this turn:** a22e905 (dispatchKeyEvent windowsVirtualKeyCode), fixture email gate fix
(form posts to /done, not /form — the email key was unsatisfiable), Shift modifier for @,
insert_text fill, S5 fill hardening (commit list in TODO).
**After 65/65:** gates battery (scripts/run_gates_battery.sh), GATE 4: docs/qa/FINAL_ACCEPTANCE_AUDIT.md
(10 distinct inline PNGs — the audit captures exactly 10, hero = 02-studio-light.png or
06-browser-canvas.png), README hero refresh, push, tag v2.0.0-verified + CI check.
**Env gotchas:** every sandbox reset wipes cargo + node_modules + ui/dist (rebuild: rustup minimal;
cd ui && npm install && npm run build; the dist guard in the audit fails fast on a stale bundle).
Run: M8_CHROMIUM=/home/z/.cache/ms-playwright/chromium-1200/chrome-linux64/chrome python3 tests/e2e/final_acceptance_audit.py (~8 min).
