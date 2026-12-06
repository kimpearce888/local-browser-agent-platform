# ADR-033: Split Sandbox — Chromium Isolation vs Python REPL Sandbox (M3-01)

**Status:** Accepted · **Date:** 2026-12-06 · **Milestone:** M3-01
**Scope:** `crates/policy-security` (new `sandbox` module), `crates/api-server` (`ControlPlaneConfig`, v4 browser launch path)

## Context

PSD §3.4 requires two INDEPENDENT isolation domains: Chromium keeps its
native sandbox (no `--no-sandbox` in Restricted mode), and the Python REPL
worker gets a sandbox with zero access to the Chromium `user_data_dir`,
`$HOME`, `~/.ssh`, or host keyring sockets. On Ubuntu 24.04 with
`apparmor_restrict_unprivileged_userns=1` the platform must detect the
restriction honestly and never silently downgrade to Trusted Host.

## Decision

### 1. Two explicit modes, Restricted is the default

`SandboxMode::{Restricted, TrustedHost}` — `LBAP_SANDBOX_MODE` parses
strictly (unknown values are an ERROR, logged, and fall back to
Restricted, never TrustedHost). Restricted: Chromium launch args are
filtered of `--no-sandbox`/`--disable-setuid-sandbox` even when a caller
supplies them, and a root (uid 0) launch is an honest
`ChromiumDecision::Refused` surfaced as a 502 with a reason that names
the escape hatch (`LBAP_SANDBOX_MODE=trusted-host`). TrustedHost is the
explicit operator opt-in that restores the M1-11 root-in-CI behavior
(only there is `--no-sandbox` appended).

### 2. Kernel honesty, not vibes

`detect_userns_status()` reads
`/proc/sys/kernel/apparmor_restrict_unprivileged_userns`: absent sysctl
= Unrestricted (the kernel predates the restriction), `1` = Restricted.
`Helpers::probe()` verifies `bwrap` presence on PATH and — critically —
runs a REAL `unshare -Ur true` exec (bounded 5 s): a binary that cannot
actually create a userns (seccomp/old kernel) does not count.
Restricted + Restricted-userns + no helper = refusal with the reason;
Restricted + non-root + helpers = launch with native sandbox intact.

### 3. The REPL plan is audited before it exists

`build_repl_plan(ReplSpec, ForbiddenSet)` returns a fully-formed,
audited `ReplSandboxPlan` or the list of audit violations:

- **Environment scrub**: allowlist (`PATH`, `LANG`, `LC_ALL`, `TERM`,
  `LBAP_API_*`) + derived keys only; `HOME` is PINNED to the writable
  session workspace (never inherited); denylist (identity, SSH agent,
  GPG, DBus, XDG runtime dirs, DISPLAY, LBAP_* host layout keys) is
  removed twice — by omission from the allowlist AND by an explicit
  post-pass (defense in depth if the allowlist ever drifts).
- **Private tmp**: `TMPDIR` pinned to `workspace/tmp`; under a kernel
  tier the mount namespace mounts a fresh tmpfs on `/tmp` (verified by
  test: a host `/tmp` marker file is INVISIBLE inside the namespace).
- **ForbiddenSet audit**: the real `$HOME`, the session's Chromium
  profile working dir, and host keyring sockets must not appear in any
  env value or argv element — violations refuse the plan.
- **IPC token file** must live INSIDE the workspace (M1-08 pattern).

### 4. Tiers are honest about their strength

- `Bubblewrap` (probed): full unshare set + read-only `/usr`,`/lib`,
  `/lib64` binds, private tmpfs, writable workspace only. Strongest;
  argv builder is real and used when bwrap exists.
- `UsernsMount` (`unshare --user --map-root-user --mount --pid --fork`):
  real user+mount+PID namespace + private tmpfs inside the ns +
  scrubbed env. Verified live in this sandbox.
- `EnvHardened` (no kernel helper): scrubbed env + workspace-pinned
  tmp + `python3 -I`. Documented as NOT a kernel boundary — the tier is
  surfaced so callers (and later M3-08 canary tests) can assert it.

### 5. Wiring

`ControlPlaneConfig.sandbox_mode` (env `LBAP_SANDBOX_MODE`) flows into
`v4b::launch_options(mode)`; the browser-create handler maps a refusal
to the existing honest 502 launch-failure shape. The test harness
constructs TrustedHost EXPLICITLY in its `ControlPlaneConfig` literals
(CI runs as root) — the production default stays Restricted. The new
e2e test `restricted_mode_refuses_root_chromium_launch_honestly`
exercises the real handler path as root.

## Evidence

- `policy-security` lib: 14 unit tests (mode parse strictness,
  procfs-consistent detection, decision matrix, audit refusals, env
  scrub, tier-vs-helpers).
- `policy-security/tests/sandbox_e2e.rs`: 4 integration tests — a REAL
  python child spawned under the audited plan verifies its own
  confinement (HOME=workspace, no SSH_AUTH_SOCK, cwd pinned); the
  UsernsMount tier proves host-`/tmp` invisibility; the root refusal is
  asserted via the real decision function; a profile-dir reference in
  argv is refused.
- `api-server/tests/v4_compat.rs`: `restricted_mode_refuses_root_chromium_launch_honestly`
  (real handler, 502 + sandbox reason).

## Alternatives considered

- Container-per-worker (podman/nsjail): probed as unavailable in the
  target sandbox; deferred until a runtime ships with deployments —
  the helper probe will select it automatically once present.
- Rejecting `unshare`-only isolation as insufficient: rejected for M3-01
  because mount+PID namespaces already deliver the PSD-mandated private
  tmp and process-tree separation; bwrap tier upgrades transparently.

## References

- `crates/policy-security/src/sandbox.rs`
- `crates/policy-security/tests/sandbox_e2e.rs`
- `crates/api-server/src/queries.rs` (`ControlPlaneConfig.sandbox_mode`)
- `crates/api-server/src/v4b.rs` (`launch_options(mode)`)
