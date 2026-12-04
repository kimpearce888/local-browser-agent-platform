# Known Pitfalls & Verified Fixes — LBAP v5.0

1. **`chat.z.ai` Ephemeral Sandbox Between Turns:** Uncommitted/unpushed files vanish on the next user turn, background servers die, and `chat.z.ai` may auto-commit `tool-results/` or flip file modes. **Fix:** Run `git config core.filemode false`, ignore `tool-results/`, verify `git status` + `git pull --rebase origin main` at turn start, and push verified commits via `python3 scripts/git_sync.py` before ending every turn.
2. **Ubuntu 24.04 AppArmor Blocks Bubblewrap + Nested Chromium Sandbox:** `apparmor_restrict_unprivileged_userns=1` + `no_new_privs` kills nested Chromium sandbox. **Fix:** Keep Chromium in its own isolation unit with native sandbox intact; isolate Python REPL separately.
3. **Copied Linux Chrome Profiles Lose Cookies Inside Sandbox:** Linux Chrome encrypts cookies with host desktop keyring. **Fix:** Warn users on Chrome import; prefer LBAP-managed profiles authenticated via Human Takeover.
4. **`Page.startScreencast` Emits Zero Frames on Static Pages & Breaks `<select>`/IME/Clipboard:** **Fix:** Use wall-clock PTS ticker in MP4 recorder, lock viewport during agent runs, handle clipboard/IME via `Input.insertText`, and offer one-click "Open Native Chromium Window".
5. **`Agent.run(timeout=...)` Kills Runs During Human Handoff:** **Fix:** Enforce active execution timeout in Rust (paused while `awaiting_human`) or end cleanly at handoff checkpoint.
6. **Local Models OOM Under Default `max_context_chars=240_000`:** **Fix:** Query server context length and clamp `max_context_chars = int(ctx_tokens * 3.0 * 0.72)`.
7. **SQLite WAL Retains Deleted ZDR Rows:** **Fix:** `PRAGMA secure_delete = ON;`, `PRAGMA wal_checkpoint(TRUNCATE);`, `VACUUM;`, and avoid persisting ephemeral ZDR prompts.
8. **Profile Snapshot Bloat (500MB–2GB):** **Fix:** Exclude `Cache/`, `Code Cache/`, `GPUCache/`, `GrShaderCache/`, `ShaderCache/`, `GraphiteDawnCache/`, `Service Worker/CacheStorage/`, and `Crashpad/`.
9. **`browser_use.feedback()` Bypasses `ANONYMIZED_TELEMETRY=false`:** **Fix:** Block PostHog and Browser Use telemetry/feedback endpoints in the Split-Plane Egress Proxy by default.
