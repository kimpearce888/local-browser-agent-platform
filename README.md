# Local Browser Agent Platform (LBAP v5.0)

**A 100% free, open-source, local-LLM-first replacement for Browser Use Cloud** — built for **LM Studio, Unsloth Studio, Ollama, llama.cpp, vLLM, and SGLang**, with authentic Browser Use Cloud V4 Agent + Browser Infrastructure parity.

One binary serves everything: the V4-compatible REST API, the web control plane UI (17 pages + recordings), a per-session egress policy gateway, a split-sandbox worker plane, durable PostgreSQL/S3 backends — all local, nothing phones home.

## What it does

- **Runs real browser agents**: a task in, a verdict out — real Chromium drives real pages through the policy gateway, every turn streams over the live viewer, recordings (MP4) + network HAR land per session.
- **Web control plane at `/`**: Overview, Setup Wizard, Agents, Runs & Live Viewer (human takeover), Sessions (share links), Browsers, Profiles, Models & Qualification, Diagnostics, Proxies, Extensions & Stealth, Integrations & Webhooks, Approvals & Secrets, Audit & IAM, Teams, Workspaces, **Workflows & Schedules**, **Recordings & HAR**.
- **Workflows**: multi-step browser flows with versioning, deterministic repair gates, execution ledgers, and cron/interval/webhook schedules with overlap policies — the scheduler fires in-process (M10-04), no sidecar needed.
- **Approvals**: payment/step gates with digest-bound single-use grants; the session timeout PAUSES while a human decides (the `request_human_handoff` tool, M10-03).
- **Split-plane security (PSD)**: workers run inside an audited sandbox plan (scrubbed env, `HOME`/`TMPDIR` pinned to the run workspace, bubblewrap/user-ns tiers when available); Chromium and Python egress traverse a per-session policy gateway (telemetry deny list, loopback LLM route prefixes, domain allow-list mode).

## Install

### Desktop installers (zero-terminal, recommended — M12)

Download the native installer for your OS from
[GitHub Releases](https://github.com/kimpearce888/local-browser-agent-platform/releases)
and double-click it:

| OS | Installer |
| --- | --- |
| macOS (Apple silicon + Intel) | `.dmg` — drag LBAP into Applications |
| Windows | `.exe` — NSIS setup wizard |
| Linux | `.AppImage` (any distro) or `.deb` (Debian/Ubuntu) |

The desktop shell (Tauri v2) starts the control plane in-process on
`127.0.0.1:8674`, auto-provisions standalone Python 3.12 + the locked
host worker + verified Chrome for Testing into the app data dir on
first run, and opens the Studio UI — no Docker, no terminal.

### Native Linux build (developers)

```bash
# prerequisites: rustup (stable), node22 (npm ships with node), uv, python3.12
./packaging/build-linux.sh          # release build + UI + .deb under target/deb/
sudo dpkg -i target/deb/lbap_*.deb  # binaries in /usr/bin, UI in /usr/share/lbap/ui-dist
```

`LBAP_UI_DIST` points at the staged UI (set by the package's environment file). Build it yourself with `cd ui && npm install && npm run build`.

## Run

```bash
lbap-api-server                    # 127.0.0.1:8674 (loopback-first)
LBAP_BIND=0.0.0.0:8080 lbap-api-server   # container-style bind (M10-06)
LBAP_API_PORT=9000 lbap-api-server       # port-only override, still loopback
```

| Env | Default | Meaning |
|---|---|---|
| `LBAP_BIND` | `127.0.0.1:8674` | listen address (`host:port`) |
| `LBAP_API_PORT` | `8674` | port-only override (loopback) |
| `LBAP_DATA_DIR` | XDG data home | durable state root (SQLite default; PG/S3 via compose env) |
| `LBAP_UI_DIST` | auto-discovered | built UI directory |
| `LBAP_WORKER_DIR` | repo checkout | host-worker checkout (bundled in the image) |
| `LBAP_CHROMIUM_PATH` | auto-discovered | Chromium executable |
| `LBAP_RECORDING` | off | `1` enables MP4 session recordings |
| `LBAP_EGRESS_PROXY` | off | `1` spawns per-session policy-gateway proxies |
| `LBAP_INDEPENDENT_JUDGE` | off | `1` runs the post-run judge on a separate model |

## Configure a model

`LBAP_LLM_PROVIDER` picks the provider (M10-02): `lm_studio` (default, `LBAP_LMSTUDIO_URL`, default `http://127.0.0.1:1234`), `ollama` (`LBAP_OLLAMA_URL`, default `:11434`), `unsloth` (default `https://api.unsloth.studio`; create the vault secret `unsloth-api-key` on **Approvals & Secrets** with your `sk-unsloth-...` key), or `custom` (`LBAP_LLM_BASE_URL` — any OpenAI-compatible endpoint; a bare `LBAP_LLM_BASE_URL` keeps its old meaning). Dialects: `LBAP_*_DIALECT=openai|anthropic`. Local providers resolve against what the server REALLY serves (dead server or empty list = honest error at run creation).

## Use it

- **UI**: open `http://127.0.0.1:8674` — the Setup Wizard walks providers, storage, and IAM; Runs shows live verdicts (watch a session's canvas from any active run row).
- **SDK**: point `browser-use-sdk` at `http://127.0.0.1:8674/api/v4` (49/51 surface methods verified — `docs/compat/`).
- **Schedules**: create a workflow on **Workflows & Schedules**, attach a cron/interval schedule; the in-process ticker fires due schedules and the executions ledger shows every fire.
- **Recordings**: enable `LBAP_RECORDING=1`, run an agent, play the MP4 / read the host-redacted HAR summary on **Recordings & HAR**.

## Security posture (read this)

- Loopback-first: nothing listens on a public interface unless you set `LBAP_BIND` yourself.
- The worker plane is sandboxed ALWAYS (scrubbed env, pinned `HOME`/`TMPDIR`, kernel tiers when the host provides them); payments are approval-gated (default threshold `0` cents); the egress gateway is opt-in via `LBAP_EGRESS_PROXY=1` and never points at a non-loopback proxy.
- The vault (approvals page) seals API keys and share capabilities never expose secrets; the HAR summary is host-redacted by design.

## Development

```bash
cargo test --workspace            # Rust suites (CARGO_PROFILE_TEST_DEBUG=0 recommended)
cd python && uv run --group dev pytest tests -q   # worker suites
cd ui && npm run test             # UI suites (vitest)
LBAP_UI_SMOKE=1 python3 tests/e2e/ui_pages_smoke.py   # 9-leg UI smoke (real Chromium)
python3 scripts/agent_status.py --strict               # state/ledger gate
```

`.agent/state/` carries the build ledger (TODO/PROGRESS/COMPLETED/HANDOVER) — every milestone task lands with its verification evidence. `docs/adr/` holds the architecture decision records; `docs/qa/e2e-proof/` the visual QA evidence.

## License / provenance

See `THIRD_PARTY_NOTICES.md` (generated) and `packaging/gen_sbom.py` (CycloneDX + SPDX SBOMs ship with every release build).


## Screenshots

The Browser Use Cloud Studio (React 19 + Tailwind + lucide) driving a real local run —
from the Final Hostile Acceptance Audit (`docs/qa/FINAL_ACCEPTANCE_AUDIT.md`, 65/65 checks,
10 distinct full-page screenshots, zero console/page errors):

![Agent session with workspace files](docs/qa/e2e-proof/screenshots/04-agent-session-files.png)

*The 3-pane Studio: session chat with the `Worked for` accordion, live browser canvas,
and the workspace Files pane with the run outputs + the uploaded file (byte-exact).
The full 10-shot walkthrough — light-mode shell, provider qualification, takeover form,
share capability URL, recordings + HAR — lives in the audit doc.*
