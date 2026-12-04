---
name: split-sandbox-and-egress-security
description: Implement decoupled Chromium vs Python sandboxing, the Split-Plane Egress Proxy for local LLMs + SSRF/telemetry blocking, secret canary redaction, and verified ZDR cleanup.
---

# Skill: Split-Sandbox & Egress Security Engineering

1. **Decoupled Isolation:** Chromium runs with native sandbox intact (no `--no-sandbox` in Restricted mode). Python REPL runs in a separate sandbox with zero access to Chromium `user_data_dir`, `$HOME`, `~/.ssh`, or host keyring sockets. On Ubuntu 24.04 AppArmor userns restrictions, report honestly — never silently downgrade to Trusted Host.
2. **Split-Plane Egress Proxy:** Bridges ONLY configured LLM inference routes to local LM Studio/Unsloth/Ollama (blocking admin routes like model download/unload from Python), resolves DNS immediately before connect to block DNS rebinding/loopback/RFC1918/CGNAT/link-local/metadata IPs, and blocks PostHog + Browser Use telemetry/feedback hosts across BOTH Chromium and Python.
3. **Secrets & ZDR:** OS keyring + Argon2id/XChaCha20-Poly1305 vault, Origin-Verified Credential Fill Broker (never returning secrets to Python), canary leak tests, and SQLite ZDR (`PRAGMA secure_delete = ON`, `wal_checkpoint(TRUNCATE)`, `VACUUM`, plus local-LLM-log notice).
