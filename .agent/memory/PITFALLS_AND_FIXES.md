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
10. **Spec Assumed Versions May Not Exist Upstream (caught in M0-03):** Starter notes claimed `browser-use 1.0.11` (Dec 2) but live PyPI showed `1.0.9` as latest stable. **Fix:** ADR-009 — pin the verified truth, document the spec delta, re-verify when the assumed version ships. Never lock a fictional version.
11. **SQLite Event `kind` Column Write/Read Asymmetry (caught in M0 tests):** Storing bare enum names (`run_state_changed`) breaks `serde_json::from_str` on read ("expected value"). **Fix:** Store the JSON string form (quotes included) via `serde_json::to_string(&kind)` so reads deserialize directly.
12. **IPv6 Text Groups Are Hexadecimal (caught in M0 tests):** AWS IMDS IPv6 metadata `fd00:ec2::254` ends in segment `0x0254`, NOT `0x00fe` (decimal 254). **Fix:** `Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x0254)`; regression test in `policy-security/src/egress.rs`.
13. **Clippy `-D warnings` Traps in Fresh Crates (caught in M0):** `#[must_use]` on a fn returning axum's must-use `Router` → `double_must_use`; `iter().any(|h| *h == host)` → `manual_contains` (use `.contains(&host)`); unused crate/workspace deps (`serde`, `tower-http`, unused internal-crate entries) → manifest warnings that break `-D warnings` discipline. **Fix:** declare only what each M0 crate truly uses; add deps in the milestone that uses them (ADR-010).
14. **Piped Gate Commands Mask Failures:** `cargo test 2>&1 | grep …` succeeds if grep matches even when cargo exits 101 — a "TEST OK" echo after a failed gate is false evidence. **Fix:** `set -o pipefail` before piped gates and check `$?` explicitly; never report a gate as passed without exit-0 proof.
15. **GitHub Actions `pnpm/action-setup@v4` Fails Without a Version (caught in M0 CI):** The web-ui job died at "Setup pnpm & Node" with `Error: No pnpm version is specified.` because `ui/package.json` had no `packageManager` field. **Fix:** `"packageManager": "pnpm@9.15.9"` in `ui/package.json` PLUS explicit `version: 9.15.9` input on `pnpm/action-setup@v4` (the action runs at repo root and cannot see `ui/package.json`). Always watch the Actions tab after the first push that activates a new CI job.


## 2026-12-05 — M1-11 gate: CDP wire-generation lessons (ADR-021)

1. **CfT 140+ headless: NO page-domain sessionId routing on the browser-wide
   socket.** Commands → `-32601 "wasn't found"`, events never emitted. Use
   PAGE-level sockets (`/json/list` → `webSocketDebuggerUrl`) +
   `CdpGateway::connect_page` (no attach, no sessionId injection).
   Test: `direct_page_socket_never_routes_session_ids`.
2. **Bind screencast BEFORE navigating.** Cross-process nav detaches the page;
   `startScreencast` afterwards → `-32000 "Not attached to an active page"`.
3. **Chromium 158 screencast wire change (verified vs live `/json/protocol`):
   `Page.screencastFrame` params = `{data, metadata, sessionId:int}` — the
   frame NUMBER replaced string `frameId`; `screencastFrameAck` wants
   `{sessionId:<int>}`. Parse BOTH generations; ack per generation.
   Test: `screencast_frame_decodes_chromium_158_shape`.
   Without acks the browser stops after 2 frames.
4. **IPC `bye` = "queue empty", NOT connection close** — closing on bye broke
   the worker's polite `shutdown` (broken pipe). Server keeps serving until
   the worker's own shutdown.
5. **reqwest::blocking + process waits inside tokio tests panic at drop**
   (blocking runtime inside async). Always `spawn_blocking`. CfT zip
   (208 MB) exceeds reqwest::blocking's 30 s cap on slow links →
   `M1_CFT_ZIP` pre-fetched-archive seam (installer still sha256-verifies).
6. **Profile rows must exist before `profile_sessions` links** (FK) and the
   supervisor knows the profile id BEFORE any row exists →
   `ProfileStore::create_with_id` (idempotent per id).
7. **Broadcast Lagged kills naive `while let Ok(rx.recv())` pumps** — handle
   Lagged explicitly or the stream dies silently.


## 2026-12-05 — M2-01 lessons (ADR-022)

1. **`str.replace("", new)` blows up exponentially** — an empty search string
   inserts `new` between EVERY character (2.6 MB HANDOVER at 6ed31bc).
   Always assert the search string was found: `needle in src` before replace,
   or use bounded `re.sub` with count=1.
2. **Quota checks must be replacement-aware**: SUM(size) + incoming over-
   counts when a re-upload at the same path replaces a bigger file — check
   `used - replaced_at_path + incoming` inside ONE connection closure.
3. **Message queues**: cancel is legal only pre-claim (pending → cancelled);
   claimed = dispatching is committed (consumed/failed only). Reorder must
   be an exact permutation of PENDING ids; renumber AFTER the highest
   non-pending position so history never interleaves.
4. **A new interrupt supersedes older pending interrupts** on append.
5. **rusqlite closures**: a single-expression `with_conn` closure returning
   `query_row(...)` fails to coerce rusqlite::Error → StorageError — use
   `.map_err(StorageError::from)`; and `[x.to_string()]` param arrays can
   mismatch — prefer `params!`.


## 2026-12-05 — M2-02 lessons (ADR-023)

1. **Facade owns status mapping, never the store**: v4 lacks LBAP's
   created/validating/provisioning — `v4_run_status()` folds them into
   queued/dispatching; BrowserSessionStatus is a two-state VIEW
   (active|stopped) over the session graph.
2. **An openapi-driven validator earns its keep immediately**: it caught
   4 real drifts (enum values, NetworkPolicyDomainList wrapper objects,
   IntegrationResponse full field list, list-view projections trimmed
   below required fields). Fix the facade, never the validator.
3. **ExtensionStore path seam**: derive `{id}.zip` from a caller-chosen
   id (register_with_id, ADR-021 pattern) BEFORE writing bytes — the
   register-then-rename dance leaves path/id mismatches.
4. **Error→status mapping is coarse**: keep store messages carrying the
   keyword the facade maps on ("must" → 409), or the mapping silently
   degrades to 500.
5. **Sandbox toolchain churn**: rustup/CARGO_HOME does not survive every
   recycle — reinstall with `rustup-init -y --profile minimal` when
   `cargo: command not found`; repo files always survive.


## 2026-12-05 — M2-03 lessons (ADR-024)

1. **The real SDK is the contract, not the schema dump**: pydantic
   response validation caught 8 wire drifts our openapi schema validator
   accepted (presign-vs-multipart upload, RunSummary-cancel, str->str
   metadata maps, categories as list[str], RunEvent {runId,id,ts,type,data},
   share-null semantics). Always gate a facade on the real client.
2. **Presigned uploads need an id-before-bytes seam**: register the file
   row at presign time (declared size, sha NULL) and finalize on PUT —
   ids stay stable for attachedFileIds; re-presign updates in place.
3. **FK-safe cascades**: delete/purge order is messages -> runs (ZDR) ->
   session row; cancelling messages is NOT deletion and breaks the FK.
4. **wait_for_event needs API-caused events**: append run.created at
   create and run.state_changed {to: cancelled} at cancel, or the SDK's
   terminal polling times out against an empty event log.
5. **Rebuild before harness runs**: the harness launches the debug
   binary — a stale build makes fixes look absent; build first, then run.
6. **Sandbox churn**: cargo/rustup AND the cwd can reset between
   commands; reinstall rustup on `cargo: command not found`, always cd
   with absolute paths.


## 2026-12-05 — M2-04 lessons (ADR-025)

1. **Read the pinned library's source, not memory**: browser-use 1.0.9
   replaced the 0.x history API — usage lives on `result.usage` (dict:
   input/output/cache_read/cache_write/requests) and cost on
   `result.cost_usd` (genai-prices, None when unknown). 0.x names raise
   with `removed` errors.
2. **Never invent prices**: the facade cannot price arbitrary local
   models; cost is real only when the worker's engine knows the price.
   Token totals are the primary real number.
3. **Dollar strings need 4 decimals**: 2dp collapses real sub-cent LLM
   costs to "0.00"; the contract says string, not precision.
4. **TestEnv grew a `db` field** for tests that must simulate supervisor
   persistence (RunStore::set_usage) — reuse it instead of rebuilding
   state by hand.
5. **Sandbox churn resets /home/z/.venv and uv venvs**: re-run
   `uv sync --frozen` and reinstall browser-use-sdk==3.12.1 before
   python/harness work; reinstall rustup on `cargo: command not found`.


## 2026-12-05 — M2-05 lessons (ADR-026)

1. **SDK metadata is dict[str, str]**: nested objects (metadata.browser =
   {...}) fail BrowserSessionView validation — every session fact goes in
   a flat string key (browserLaunched="true", browserPid="123", ...).
2. **ChromiumSupervisor needs an existing browsers root**: create_dir_all
   the cache root in BrowserRuntimeState::from_config, or launch fails
   with a bare "No such file or directory".
3. **Idempotent stop must bypass the state machine**: cancelled ->
   cancelled is an illegal transition (409) — check is_terminal() first
   and return the durable view.
4. **Playwright chromium layout matches CfT**: chromium-<ver>/chrome-linux64/
   chrome under ~/.cache/ms-playwright — resolve newest version dir; the
   M1-11 launch flags matter (--no-sandbox as root; --disable-gpu kills
   compositing; software GL is fine).
5. **spawn_blocking for launch AND stop**: both block (DevToolsActivePort
   wait; SIGTERM/SIGKILL grace) — never on the async runtime.
6. **Move lease into the closure**: stop destructures LiveBrowser; a
   partial move + borrow of the same struct will not compile — take the
   handle out first, then lock the lease via reference.


## 2026-12-06 — M2-06 lessons (ADR-027)

1. **serde_json::Value has no contains_key** — use get(key).is_none() or
   as_object_mut() + insert when merging flat metadata maps.
2. **Destructure-then-move, never ref-while-moving**: stop_live_tree
   needed `let lb = live?; let LiveBrowser { handle: mut h, lease, viewer, .. } = lb;`
   — a `ref` borrow alongside a moved field fails E0382, and
   destructuring `live?` directly borrows a dropped temporary (E0716).
3. **Workspace reqwest has NO json feature** (blocking+rustls only):
   tests use .header("content-type", ...) + .body(to_string()) and
   .text().await + serde_json::from_str.
4. **Route conflicts panic at startup**: axum Router::merge rejects
   duplicate paths — per-session viewer lives at {session}/live and
   {session}/stream so the M1-11 detached trunk keeps /api/v1/viewer/{session}.
5. **Reaper testability**: config.browser_session_timeout_secs=0 makes
   every live tree instantly expired — tests call reap_expired_browsers
   directly instead of sleeping; the real loop only exists inside the
   serve runtime (Handle::try_current guard).
6. **Real WS tests**: spawn axum::serve on 127.0.0.1:0 with
   queries::build_router, connect via tokio-tungstenite, assert the lease
   snapshot AND a frame with payload > 100 bytes — schema-shaped stubs
   would not catch a dead multiplexer.


## 2026-12-06 — M2-07 lessons (ADR-028)

1. **Idempotent patch scripts must guard EVERY replacement**: the
   config-literal loop (`src.replace(...)` without a `new in src` guard)
   ran twice when the script was re-invoked and duplicated
   `share_ttl_secs` five times across three files. Guard or count first.
2. **rusqlite FromSqlConversionFailure takes Box<dyn Error>** —
   `e.to_string().into()`, not the bare String.
3. **SessionState has NO Stopped variant** (Queued/Dispatching/Running/
   Completed/Failed/Cancelled); session status strings come from
   `s.status.to_string()` — never hand-map.
4. **Patching `.route(...)` chains**: match the FULL route entry
   including its closing paren; a partial anchor leaves a stray `)` and
   axum reports it as an unmatched delimiter at the fn brace.
5. **SDK docstrings are contracts**: create_share's "reusing its token
   if one exists" made POST an upsert (no rotation), and get_share's
   null mapping made "never shared" an honest null — both verified
   against browser_use_sdk 3.12.1 source before implementing.
6. **Read-time truth for expiry**: report `isActive=false` for an
   expired-but-active row (effectively_active(now)) instead of mutating
   on read; capability routes re-check the same predicate so the URL
   and the view can never disagree.


## 2026-12-06 — M2-08 lessons (ADR-029)

1. **env() builds the BARE v4 router**: routes merged only in
   `build_router` (challenge, viewer trunk extras) are invisible to
   `v4_compat` tests using `e.app` — build the full router explicitly.
2. **Struct-literal fields evaluate in written order**: read a Copy
   field (`cdp_port: handle.cdp_port`) BEFORE the field that moves the
   owner (`handle`).
3. **Regex for numeric literals must allow underscores**: `86_400`
   breaks `\d+`; use `[\d_]+`.
4. **Write-tool heredoc contamination**: a trailing shell line pasted
   into a generated .py — trim generated scripts to code only.
5. **reqwest was dev-dependency-only in api-server** and the workspace
   version lacked `json`; solver dispatch needed both moves.
6. **No cdpPort in the browser view (by design)**: tests discover the
   DevTools port from `browsers-cache/working/**/DevToolsActivePort` —
   the same file ChromiumSupervisor reads.
7. **Assert the report you just created**: solver-dispatch tests need a
   FRESH detect before the failing dispatch, or the flag from the
   earlier successful dispatch leaks into the assertion.


## 2026-12-06 — M2-09 lessons (ADR-030)

1. **browser-use 1.0.9 has NO Agent(instructions=)** — the extension
   points are `extend_system_message: str` and `Tools.action(docstring)`
   (registry.functions: Tool .name/.function/.description).
2. **The worker venv has no yaml**: parse the SKILL.md frontmatter
   subset (top-level scalars) rather than adding a dependency.
3. **RunStore::set_column allowlists columns** — a new runs column needs
   the allowlist entry, not just the migration.
4. **Python error summaries: prefer the `File "…", line N` traceback
   line** over the bare SyntaxError line — it carries the number.
5. **Worker config is supervisor ENV** (no per-run dispatch): durable
   per-run selection (runs.skills, migration 8) + env delivery
   (LBAP_SKILLS_DIR/LBAP_SKILLS) are separate layers; document both.
6. **Register helpers BEFORE Agent construction** — the Agent snapshots
   the Tools registry at construction time.
7. **uv run --with browser-use-sdk==3.12.1** is required for the SDK
   gate after a sandbox reset (the plain venv lacks the SDK).


## 2026-12-06 — M2-08a lessons (ADR-031)

1. **clap bool args are flags** — `--active false` fails to parse; value
   flags that must accept `true|false` take a String and parse it.
2. **`#[must_use]` on `-> Result<_, E>` collides** with Result's own
   must_use (clippy already_must_use) — drop the attribute.
3. **Map CLI commands only to routes you READ in the router source** —
   the inventory grep missed multiline `.route(` chains twice; use
   `grep -A2` before trusting a path exists.
4. **challenge GET returns honest null WITHOUT a session lookup** —
   exit 0 on an unknown session; the other challenge verbs 404.
5. **serve() returning the bound addr is not enough for tests** — tests
   need serve-in-background: `spawn_serve` binds, spawns axum::serve,
   returns the addr immediately; caller keeps the runtime alive.
6. **One JSON doc on stdout even for clap usage errors** — use
   `try_parse_from` and print the failure doc yourself.


## 2026-12-06 — M2-08b lessons (ADR-032)

1. **2026-07-28 removed initialize** — `LATEST_WITH_INITIALIZE` is
   `2025-11-25`. An initialize client negotiating against our dual-era
   server lands on 2025-11-25 (correct); the stateless era uses
   `server/discover` + per-request `_meta` (SEP-2575 requires
   protocolVersion + clientCapabilities on EVERY stateless POST).
2. **Streamable HTTP POSTs need `Accept: application/json,
   text/event-stream`** or rmcp answers 406 (text body, not JSON).
3. **Client auth**: `auth_header` takes the RAW token (transport adds
   `Bearer `); `allow_stateless = true` needed to accept a sessionless
   2026-07-28 server; client Discover mode =
   `serve_client_with_lifecycle((), transport, ClientLifecycleMode::Discover{preferred_versions})`
   with `StreamableHttpClientWorker::new(client, config)` +
   `StreamableHttpClientTransport::spawn(worker)`.
4. **Non_exhaustive rmcp types** (`Tool`, `InitializeResult`,
   `StreamableHttpServerConfig`): construct via `new()`/`Default` then
   assign pub fields — literal init fails with E0639.
5. **Per-request server instances need shared state injected** — the
   Streamable HTTP factory builds a server per request; MRTR must live
   in an Arc owned by the router closure.
6. **rmcp maps McpError to 4xx HTTP** — assert the JSON-RPC body's error
   code, not the HTTP status, for protocol-level failures.
7. **Disk: target/debug/incremental can eat GBs** — rmcp+aws-lc-sys
   pushed the sandbox to 100%; `rm -rf target/debug/incremental`
   recovered 1.5G without a full rebuild.

8. **Browser-create response layout** (M2-10): no top-level boolean flags —
   `metadata.browserLaunched` is the STRING "true", `metadata.browserCdpPort`
   a string, and `cdpUrl` the REAL DevTools WS endpoint; DevToolsActivePort
   lives under the browsers-cache/profile root, not the data dir.

9. **M3-01 pitfalls**: `target/debug/build` alone can eat 6.4G on this
   disk (aws-lc-sys compiles OpenSSL from source) — on disk pressure run
   `cargo clean` + `CARGO_INCREMENTAL=0`; `unshare -Ur true` is the REAL
   probe (binary presence is not enough); python `-c` takes ONE argument
   (probe scripts must be a single string); Workspace deps must be added
   to `[workspace.dependencies]` before crates can inherit them.

10. **M3-01 CI lessons** (fixed in 63f77e7/6982c8f): (a) crash-dump files
   named `core` from chromium/unshare test runs get staged by `git add -A`
   and exceed GitHub's 100MB limit — `core`/`core.*` are now gitignored;
   check `git status` for stray dumps before any push. (b) CI runners are
   **ubuntu-24.04** where `apparmor_restrict_unprivileged_userns=1` is
   REAL: sandbox tests must branch on host facts (root / restricted-userns
   / unrestricted) instead of assuming this sandbox's profile. (c) Shared
   MCP router + parallel tests = MRTR returns another test's run — assert
   membership, not equality.

11. **M3-02 pitfalls**: (a) a std `MutexGuard` used as an `if let` scrutinee
   lives to the END of the if-let block — holding it across `.await` makes
   the whole handler future `!Send` (axum router trait bound catches it);
   bind the guarded value to a `let` FIRST, drop the guard, then await.
   (b) when inserting a helper fn between a doc-comment+`#[must_use]` and
   the fn it documents, the anchor eats the doc — check attribute placement
   after scripted patches (clippy `duplicated attribute`/`unused attribute`).
   (e2e note: e2e test policies must whitelist BOTH loopback families for
   localhost targets; test setup bugs (whitelisting the metadata IP) mas-
   querade as engine bugs — read the 403 reason body first.)

12. **M3-03a pitfalls**: (a) verify dependency versions against the real
   index — hmac 0.13.1 does not exist; sha1 is a separate crate from sha2;
   argon2/chacha20poly1305 0.6/0.11 dropped the `std` feature; getrandom
   0.4 = `getrandom::fill` (no OsRng re-export); keyring 3 renamed
   delete_password -> delete_credential. (b) the `base32` crate silently
   truncates unpadded input whose length is not a multiple of 8 — real
   TOTP seeds arrive in exactly that shape; own RFC 4648 decoder instead.
   (c) RFC 6238 B.2's SHA-256 column has transcription errata for
   T >= 1111111111 — verify crypto test vectors independently (Python
   stdlib HMAC) before trusting a printed table; document the divergence
   in the test. (d) `get_for_domain` semantics: registrable-domain suffix
   matching must be dot-anchored (evilacme.example != acme.example).

13. **M3-03b pitfalls**: (a) zeroize 1.9 REMOVED `Zeroizing::into_inner`
   — carry Zeroizing through signatures (`impl Into<Zeroizing<Vec<u8>>>`)
   instead of unwrapping; the wipe must be owned by the guard, not the
   call site. (b) a `#[cfg(any(test, feature = "x"))]` on a module DECL
   is not enough — an inner `#![cfg(test)]` inside the module file still
   wipes it under feature builds; gate both. (c) keyring file-stem scopes
   store ONE whole-blob entry per scope: parallel tests with a fixed stem
   overwrite each other — uuid-suffix every test scope. (d) the fill
   broker's security property is the ORDER (browser origin -> vault
   binding -> native fill); any reordering turns it into an exfiltration
   oracle — tests assert the order via captured CDP params.

14. **M3-04 pitfalls**: (a) `Db::with_conn` holds a NON-reentrant
   Mutex — calling any other Db method (even a read like
   `ApprovalStore::get`) from inside the closure deadlocks the test
   binary forever (two CI-style runs hung 37 and 26 minutes; the hung
   `storage-*` child processes were the tell). Read the row back inside
   the same guard or restructure. (b) `PolicyThreshold`-style env
   overrides parse AFTER trim and only accept u64; document the env name
   in the ADR or operators will guess. (c) clippy 9-arg limit: pack
   insert-shaped APIs into a `NewApproval<'_>` struct — also fixes call
   site churn. (d) ZDR ordering: checkpoint TRUNCATE BEFORE vacuum,
   then a FINAL checkpoint — VACUUM itself writes WAL pages, so a
   single checkpoint leaves a non-empty WAL and the report would lie.

15. **M3-05 pitfalls**: (a) The with_conn NON-reentrant Mutex rule
   was violated AGAIN (ScheduleStore::create -> Self::get inside the
   guard; both schedule tests hung 60 s+) — the rule now lives in
   doc-comments too: NEVER call another Db method inside a with_conn
   closure; read back within the same guard. (b) query_row by a
   NON-unique key silently returns the FIRST matching row — versioned
   rows sharing an id must read back by the full unique key
   (id, version). (c) The scheduler tick's `now` is compared against
   the schedule's real `created_at` cursor — test timestamps must be
   AFTER wall-clock creation time or the tick silently fires nothing.
   (d) chrono 0.4 deprecates NaiveDateTime::from_timestamp_millis —
   use DateTime::from_timestamp_millis. (e) json!() with a custom
   Serialize struct serializes the FIELD NAMES as declared (snake_case
   fields appear as snake_case keys) — keep test expectations and
   serde attrs in sync.

16. **M3-06 pitfalls**: (a) with_conn non-reentrant rule HELD (no
   hangs) — M3-05's doc-comments carried the lesson; keep the rule in
   doc-comments when adding stores. (b) Wire shapes: ProduceInput is
   snake_case (workspace_file_id) — a test sent camelCase and the
   provenance column came back NULL; keep serde attrs and test
   payloads in sync. (c) The REAL SlotScheduler API: acquire_among
   (&candidates, &loaded_ids) -> SlotPermit BLOCKS (never Result),
   ModelCandidate is a struct literal {provider, model_id},
   SlotScheduler is not Clone — wrap in Arc to share across spawned
   waiters; assert blocking via is_finished polling. (d) Tasks with
   no dependencies are READY immediately (vacuous all()) — the
   advance() test initially asserted nothing flips. (e) TaskClosed
   refusals take precedence over NotRunning (a completed task must
   say closed, not "not running"). (f) API validation must happen
   BEFORE the store insert or full error lists surface as 500s;
   validate() in the handler, 422 the list.

17. **M3-07 pitfalls**: (a) STRICT default policy gates EVERY
   navigation (allow_domains empty) — workflow api tests must grant a
   pending approval PER GATE; a two-gate workflow needs two grants and
   two executed resumes; "one resume completes it" assertions were
   wrong, not the engine. (b) execute() must walk from ZERO —
   start()'s cursor is decision-only, its "auto" outcomes never ran;
   trusting that cursor made tests flip-flop until the contract was
   explicit in the doc-comment. (c) `teams` the CRATE is shadowed by
   `teams` the MODULE inside api-server — extern paths need `::teams::`
   (created by M3-06's api module of the same name). (d) SlotScheduler
   saturation is per (provider, model) KEY, not per provider —
   try_acquire_among defer tests assert on the held key alone; a test
   permit must be acquired from the STATE's shared scheduler
   (get_or_init), never a fresh instance. (e) When inserting a test
   before an existing `#[test]` fn, both attributes must stay paired
   with their own fn (attribute stacking compiled into the wrong fn).
   (f) teams manifest: serde_json used only in tests -> dev-dependencies
   or cargo warns unused_dependencies.

18. **M3-08 pitfalls**: (a) Inserting a test by replacing
   `    fn plan_serializes_and_refuses_invalid_specs() {` with
   `new_test + same fn` EATS the following test's `#[test]` attr —
   clippy reports `never used` for it (dead-code, -D warnings); always
   re-add the attr after inserting. (b) std MutexGuard across an await
   point is clippy `await_holding_lock` (implied -D) — scope the guard
   in a block before any await. (c) `ModelCandidate`/`SlotScheduler`
   are not Copy/Clone — wrap scheduler in Arc for concurrent spawns,
   clone candidates per task; tokio::spawn closures need OWNED loaded
   sets too (clone the HashSet). (d) storage Db::with_conn closures
   must return Result<_, StorageError> — rusqlite errors map via
   StorageError::from, NOT StorageError::Io (no such variant).
   (e) ZDR forensic POSITIVE CONTROL is the whole point: scan the raw
   db BEFORE purge to prove the scanner can find the secret — a clean
   scan without a positive control proves nothing. (f) teams dev-deps
   needed agent-runtime + tokio (features rt-multi-thread/macros/sync/
   time) for the concurrency gate; agent-runtime does NOT depend on
   teams so no cycle.

19. **M4-01 pitfalls**: (a) tokio-postgres connect returns (Client,
   Connection) — the connection driver MUST be spawned on the runtime
   or queries hang forever. (b) tokio-postgres rows are positional:
   keep COLUMN_SELECT and row_to_run index-mapped, and add updated_at
   to BOTH when touching the select list. (c) with_client: use a
   higher-ranked closure (`for<'c> FnOnce(&'c Client) -> BoxFut<'c,T>`)
   with a NON-mut guard — tying the Client lifetime to &self makes the
   MutexGuard borrow fail; T needs Send + 'static. (d) c.execute
   returns u64, not usize. (e) RunRow has NO skills field — the
   skills() getter queries the column directly (SQLite does the same);
   don't invent fields. (f) byte strings (b"...") can't hold
   \u{...} unicode escapes — use raw utf-8 bytes. (g) seaweedfs 3.96:
   S3 auth is NOT CLI flags — it's a JSON file via -s3.config with
   identities[{name,credential,actions}]; the `-s3` family lives on
   `weed server`, not `weed master`. (h) hmac 0.13 needs
   `use hmac::KeyInit` for new_from_slice. (i) NEVER invent crypto
   test vectors: build an independent oracle script (python) and assert
   byte-identical output — and when "python-verified constants" are
   written from memory they will be wrong (20700 vs 20794); actually
   run the command. (j) pgserver exposes a UNIX-socket-only URL
   (postgresql://postgres:@/postgres?host=/tmp/...) — tokio-postgres
   handles ?host=/dir natively, no TCP needed locally.

20. **CI round 1 caught (M4-01)**: (a) PG INTEGER=int4 — tokio-postgres
   refuses i64 FromSql ("error deserializing column 5"); SQLite INTEGER
   is 64-bit, so PG flag columns must be BIGINT. (b) PostgreSQL wraps
   EVERY simple-query message (multi-statement batch_execute included)
   in ONE implicit transaction — VACUUM refuses it; one VACUUM per
   message. (c) tokio_postgres::Error's Display is bare "db error" —
   walk e.source() chain for the SQLSTATE + message (pg_err does).
   (d) There is NO created→queued edge in the PSD §4 run graph
   (created→validating→queued) — an invented edge gets refused by the
   SQLite store and the parity suite. (e) A green local run observed
   under a stale first-boot DB was a fluke — claims must be reproduced
   deterministically before they ship.

21. **SeaweedFS 3.96 S3 (dev/CI test server)**: (a) s3.json identity
   schema = `"credentials": [{"accessKey": ..., "secretKey": ...}]`
   ARRAY — the legacy flat `"credential": "secret"` field is ignored,
   leaving the identity keyless → every signed request 403
   InvalidAccessKeyId (proven with an independent boto3 probe). (b) The
   embedded S3 sits ON the filer; without filer connectivity it binds
   the port early but never serves/loads identities ("wait to connect
   to filer" loops) — cold start ~2min (levelDB + master gRPC). (c) The
   "Loaded N identities" glog line does NOT print at default verbosity;
   gate readiness on "Start Seaweed S3 API Server" (emitted after the
   static config load). (d) Canonical URI must mirror the sent path
   EXACTLY: bucket-level query ops = "/{bucket}" (no trailing slash),
   key-less PUT = "/{bucket}/", objects = "/{bucket}/{key}" — a
   trailing-slash mismatch = SignatureDoesNotMatch on LIST. (e) Empty
   query params (`prefix=`) are normalized away by HTTP stacks — omit
   them and sign what is actually sent. (f) create_bucket must accept
   409 as success (shared namespace across suite re-runs).

22. **M4-02 pitfalls**: (a) tonic 0.14 moved codegen OUT of tonic-build
   (a stub crate) into tonic-prost-build; generated code also needs the
   tonic-prost runtime crate as a dependency. (b) prost-build needs
   protoc — use protoc-bin-vendored and set PROTOC in build.rs
   (unsafe { std::env::set_var } in edition 2024+). (c) rustls 0.23.48
   with BOTH providers in the workspace (reqwest->aws-lc-rs) cannot
   auto-detect; call rustls::crypto::aws_lc_rs::default_provider()
   .install_default() (idempotent, ignore Err) BEFORE any TLS config;
   ring's provider is deprecated (no PQ). (d) tonic channels connect
   LAZILY — the mTLS handshake lands on the first RPC, so TLS-refusal
   tests must assert on a REAL call; but client-side server-cert
   verification fails EAGERLY at Channel::connect. tonic's Display is
   "transport error"; assert on {err:?} (Debug carries the rustls
   cause). (e) tonic::Code has NO as_str_name in 0.14 — Debug gives
   "FailedPrecondition" etc. (f) rcgen 0.14: CertifiedIssuer::
   self_signed(params, key) keeps both; params.signed_by(KEY, ISSUER)
   — key FIRST; field is extended_key_usages (plural). (g) PgStore as
   sync facade CANNOT call Runtime::block_on from inside a tokio
   worker ("Cannot start a runtime from within a runtime" panic) —
   dedicated OS thread + job queue + std reply channel works from any
   context; closures need + Send + 'static, jobs HRTB over the client
   borrow. (h) fence values are global-per-database — tests sharing a
   PG must assert RELATIVE monotonicity, not absolute values. (i)
   ClusterError needs its own error type (with_client_err<T, E>) —
   flatten to StorageError and typed matches break.

23. **M4-03 pitfalls**: (a) password-hash 0.6 (argon2 0.6) DROPPED
   SaltString/PHC helpers — use the raw KDF path (Argon2::new +
   hash_password_into) with a manual 16-byte salt in a self-describing
   versioned format (`lbap-argon2id$v1$...`), constant-time compare
   implemented by hand. (b) rusqlite UNIQUE violations surface as
   StorageError AFTER Db::with_conn flattening — recover typed errors
   (DuplicateEmail/DuplicateMembership) by string-matching INSIDE
   From<StorageError>, and keep with_conn CLOSURES returning
   StorageError (not the caller's error type). (c) jsonwebtoken 12:
   with BOTH rust_crypto+aws_lc_rs in the build graph, auto-detection
   panics at first sign/verify — enable the feature explicitly
   (features = ["aws_lc_rs"]) AND install the provider idempotently
   (crypto::aws_lc::DEFAULT_PROVIDER.install_default()). (d) ed25519
   signing without a full PKI crate: PKCS8 v2 DER = fixed 16-byte
   prefix + raw seed, fed to EncodingKey::from_ed_der; JWKS x =
   b64url(raw 32-byte public key). (e) axum (StatusCode, String)
   tuples render the string as BODY — a redirect needs
   Response::builder().header("Location", ...) or the browser/test
   sees no Location. (f) the IdP's issuer base URL must be built
   INSIDE the server thread AFTER binding and shipped back through a
   channel — pre-built state clones carry an empty base (InvalidIssuer
   at claim check). (g) reqwest default-features=false has NO .form()
   — hand-encode application/x-www-form-urlencoded. (h) PG restore of
   audit rows must setval the BIGSERIAL past the restored max or the
   next append collides. (i) sqlite migration numbering: ALWAYS grep
   the highest existing version before appending (a duplicate version
   is silently skipped by the apply guard). (j) integration tests
   sharing a PG: assert RELATIVE properties (fence monotonicity, chain
   head deltas), never absolute values.

24. **M4-04 pitfalls**: (a) NSS cert9.db is NOT a `certs` table —
   the shared DB uses `nssPublic` (cert DB) with one COLUMN per
   attribute named `a%lx` (lowercase hex of the CKA type) per sdb.c;
   constants came from the NSS source tree, not memory
   (pkcs11n.h/pkcs11t.h pulled raw.githubusercontent). CK_ULONG blobs
   are 4-byte BIG-endian; trust is a SEPARATE CKO_NSS_TRUST row bound
   by CKA_ISSUER+CKA_SERIAL_NUMBER. (b) rustls 0.23.48
   ResolvesServerCert::resolve takes ClientHello BY VALUE and returns
   Option<Arc<CertifiedKey>>; ClientHello::server_name() is already
   Option<&str>; any_supported_type returns Arc<dyn SigningKey>
   (don't double-wrap). (c) rcgen 0.14 has NO public DER-Name
   accessor — for NSS trust binding, hand-encode a CN-only RFC 5280
   Name and push the SAME CN into the CA params so cert.subject ==
   trust.issuer by construction. (d) tokio: multiple axum::serve
   servers inside ONE current_thread runtime DEADLOCK (serve never
   returns) — one thread + one runtime PER SERVER, and channel
   recv() order across threads is RACY (send (tag, url) tuples, never
   bind behavior to arrival order). (e) TLS test clients error on
   missing close_notify ("peer closed without sending
   TLS close_notify") — relay must call AsyncWriteExt::shutdown on
   the TLS stream. (f) tightening a shared policy (payments domain
   gate) ripples into OTHER crates' tests that assumed the looser
   semantics — grep all call sites (api-server approvals,
   storage workflows fixtures) before landing. (g) sandbox disk is
   9.9G: full workspace test binaries OOM the disk; use
   CARGO_PROFILE_DEV_DEBUG=0 (debug info off, ~30x smaller) and purge
   target/debug/build/*/out between phases; cargo clean + rebuild is
   safer than incremental purges.

25. **M4-05 pitfalls**: (a) dpkg-deb --contents prints paths WITHOUT
   the ./ prefix — assert 'usr/bin/...' not './usr/bin/...'. (b)
   docker-compose relative paths resolve against the COMPOSE FILE's
   directory (packaging/), not the repo root — `context: ..` is the
   repo root; tests must do PACKAGING / context. (c) pwsh executes
   top-to-bottom: helper functions must be defined before first use;
   a Write-tool failure can TRUNCATE a file to 0 bytes (the ps1 was
   rewritten cleanly after). (d) ar format: 60-byte headers, even-
   padding with \n, `!<arch>\n` magic — trivial to hand-roll; the
   stronger property is validating YOUR output with dpkg-deb, not
   building with dpkg-deb. (e) cargo metadata license fields are the
   offline source of truth for SBOM/NOTICES; workspace-internal
   crates without license render NOASSERTION (SPDX) / omitted (CDX)
   — never invent. (f) the packaging pytest suite runs in TWO CI
   worlds: python job (no cargo → honest skips) AND rust job (new
   step with pip3 install pyyaml pytest). (g) uv lock must rerun when
   dev deps change (pyyaml) or --frozen sync breaks CI. (h)
   scripts/dev_pg.py BLOCKS when not backgrounded — use
   `(python3 scripts/dev_pg.py > log 2>&1 &)` then sleep, and pkill
   -f dev_pg afterwards.

26. **M4-06 pitfalls**: (a) `iam restore` REFUSES an empty audit
   chain (ADR-043 fail-closed) — a clean install cannot backup/
   restore until bootstrapped; added `lbap iam init` (platform admin
   with one-time CSPRNG password + genesis audit entry) as the
   operator bootstrap, with a full CLI-payload roundtrip test.
   (b) clippy doc_lazy_continuation: a `//!` line STARTING with
   '+'/'-'/'*' is parsed as a markdown LIST ITEM continuation —
   avoid "+ SHA-256" at line start in doc comments. (c) inserting a
   new #[test] before an anchor function can STEAL the anchor's
   #[test] attribute (duplicated-attr + dead-code errors) — always
   read the insertion point first. (d) the release profile costs
   ~5G of the 9.9G sandbox disk — purge target/release after the
   gate has produced its artifacts. (e) benchmark floors must be
   PROFILE-calibrated (debug ~74k ops/s vs release floor 100k) or
   the gate fails on debug builds.

27. **M5-01 pitfalls**: (a) axum 0.8 Json extraction in a plain
   handler fn: `axum::Json::<T>::from_request(req, &())` requires
   `axum::extract::FromRequest` IN SCOPE — the method isn't inherent.
   (b) IamError::TokenRejected(String) covers BOTH invalid-token and
   scope-denial; the scope message is a stable contract ('scope <s>
   not granted') — the api-server maps on substring to 401/403. (c)
   /api/v1/iam/me under the admin prefix: decided it is self-service
   (generic api:read) — the minting convention is that client tokens
   carry api:read; without it whoami 403s. (d) merging a Router<S>
   into a GROUNDED trunk needs .with_state(state.clone()) first;
   never end a builder with .with_state after the state was consumed
   by a merge. (e) middleware response bodies must carry the SAME
   typed reason written to audit (asserted in tests). (f) adding a
   field to ControlPlaneState = patch ~17 constructor sites incl.
   tests (v4_compat.rs 14, m1_gate.rs 1); regex-patch by capturing
   the NEXT line's indentation. (g) clippy asserts: no
   assert_eq!(bool literal) (use assert!), no unnecessary
   .to_string() before &str params.

28. **M5-02 pitfalls**: (a) an echo/relay test must read EXACTLY
   payload.len() bytes — hand-counting a 20-char literal as 19 costs
   a silent half-message; derive lengths from the payload slice. (b)
   `tempfile::tempdir()` as an expression (`tempdir().unwrap().path()
   .join(x)`) drops the guard IMMEDIATELY — every later write into it
   is ENOENT; bind the guard first. (c) BufReader.lines().next() on a
   TRY_CLONE of a unix stream is safe only because auth and connect
   frames are separated by the handshake round-trip — never rely on
   that for arbitrary back-to-back frames (one relay per connection
   sidesteps it entirely). (d) a ConnPolicy that owns the Arc<AtomicUsize>
   counter must be given a CLONE — the server half keeps its own for
   open/close accounting. (e) clippy doc_overindented_list_items:
   continuation lines of doc list items need 2-space indent, not
   alignment padding. (f) probe/Client closures capturing &str must
   .to_string() before the move (borrowed data escapes).

29. **M5-03 pitfalls**: (a) inserting fns by text-anchor AFTER a fn
   whose closing `}` also matches the impl's closing pattern silently
   puts them OUTSIDE the impl — verify placement with
   `grep -n "pub fn" | tail` vs the impl brace before compiling; a
   re-anchor repair run then DOUBLED them (delete the stray copy at
   its mangled 2-space-indent signature). (b) tonic server-streaming
   RPCs require Item = Result<T, Status> — push Ok(..) into the
   channel at the source, not a stream-map at the handler. (c) tokio
   1.54 OnceCell::get_or_init is ASYNC; for a process-global test
   lock use std::sync::OnceLock<tokio::sync::Mutex<()>> (get_or_init
   sync, .lock().await for the guard held across awaits). (d) 5
   parallel #[tokio::test]s calling migrate() race CREATE TABLE
   against pg_type_typname_nsp_index — serialize with the lock.
   (e) clippy let_underscore_future: `let _ = future;` is banned —
   await the ROLLBACKs inside error paths via explicit match, not
   sync closures. (f) LbapId has no FromStr — carry the id value,
   .to_string() only at string boundaries; Created<T> accessor is
   .record. (g) queue_run-style helpers returning LbapId vs String:
   pick ONE per test file and convert once.

30. **M5-04 pitfalls**: (a) with_client_err's closure error type IS
   the outer error (Result<T, E>) — an outer
   .map_err(IamError::from) is a clippy useless-conversion; annotate
   Ok::<T, IamError> (or bare tail exprs) instead. (b) &str params
   cannot enter a 'static Box::pin(async move) closure — own them
   (to_string()) before the closure. (c) PG INTEGER columns are int4:
   try_get into i32 and widen (i64::from) at the boundary — the
   parity test catches the mismatch as "cannot convert between Rust
   i64 and Postgres int4". (d) iam TRUNCATE lists must put the
   ADR-050 tables (rate_limits, password_resets, email_verifications)
   BEFORE iam_users — FK references make user-only truncates fail
   once rows exist. (e) clippy empty_line_after_doc_comments: a
   doc-comment block followed by a BLANK line (then another item) is
   banned — attach the next item's doc directly. (f) text-anchor
   patching across fn boundaries can swallow a signature line (the
   audit( doc incident) — after each anchor patch, re-grep the
   surrounding 10 lines BEFORE compiling. (g) Python heredoc
   patches: triple-quoted strings inside '...' single-quoted
   literals break — use file-based patch scripts (scripts/*.py).

31. **M5-05 pitfalls**: (a) the CI Web Control Plane job silently
   missed `pnpm lint` for the whole v1.0 life — PSD §5 gate 3 is a
   FOUR-line command; when a gate is a command LIST, diff the CI job
   against the list verbatim, term by term. (b) throughput-floor
   benches (m4_06_bench) flake under parallel builds: the approval
   hot-path bench dips below its 50k ops/s floor while a
   release-gate build compiles in the background — run benches on an
   idle machine; a single FAILED bench is NOT a regression until
   re-run idle. (c) backgrounded `cargo test` wrappers: a trailing
   `grep -c PATTERN` with zero matches exits 1 and the harness
   reports "failed" — append `|| true` to the reporter, and trust
   the log's own exit marker. (d) a fresh sandbox needs cargo on
   PATH for BOTH pytest packaging skips and release_gate.py:
   export PATH="$HOME/.cargo/bin:$PATH" first (uv does not inherit
   login-shell env).

## M6-01 watchdog additions (ADR-052, verified 2026-12-08)

- `DispatchHub::tick()` returns `(requeued, recovered, dispatched)` — update any caller that destructured the old 2-tuple; spawn_loop ignores it.
- The watchdog's ONLY truth is the DB lease: `reclaim_expired_running` re-verifies owner+fence+unreleased+EXPIRED inside its own tx. The hub busy-set `expires_at` is a routing hint refreshed by the `RenewLease` `run:` hook — never trust it for the reclaim decision.
- `LeaseRow` has exactly 4 fields (resource/owner/fence/expires_at); the wire `LeaseReply` exposes `expires_at_ms`. Renewal never bumps the fence — claim-time-quoted reports remain valid across heartbeats.
- Watchdog e2e timing that is proven stable on this runner: claim_ttl 150ms, loop 40ms, renew ttl 1000ms, alive-leg sleep 700ms, dead-leg sleep 800ms.
- `with_client_err` ad-hoc test queries: the closure's `E` is the FINAL error type (use `String` + `.map_err(|e| e.to_string())?` inside).
