#!/usr/bin/env bash
# Cross-language integration evidence (ADR-015): a REAL Rust lbap.ipc.v1
# server (ipc_session_demo: 0600 token file + SO_PEERCRED + durable storage
# handler) driven by the REAL Python host_worker IPC client over a real
# Unix socket, exercising the full run lifecycle.
# Not part of CI (which stays hermetic); run locally after any protocol change.
set -euo pipefail
cd "$(dirname "$0")/.."

SESSION_DIR="$(mktemp -d /tmp/lbap-ipc-demo.XXXXXX)/session"
OUT="$SESSION_DIR/demo.log"
mkdir -p "$SESSION_DIR"

cargo run -q -p agent-runtime --example ipc_session_demo "$SESSION_DIR" >"$OUT" 2>&1 &
DEMO_PID=$!
trap 'kill "$DEMO_PID" 2>/dev/null || true' EXIT

# Wait for READY on the demo's stdout.
for _ in $(seq 1 100); do
  if grep -q '^READY ' "$OUT" 2>/dev/null; then break; fi
  sleep 0.1
done
grep -q '^READY ' "$OUT" || { cat "$OUT"; echo "demo server never became READY" >&2; exit 1; }

( cd python && uv run --frozen python ../scripts/cross_language_client.py "$SESSION_DIR" )

wait "$DEMO_PID"
grep -q 'SERVED shutdown' "$OUT" && echo "CROSS-LANGUAGE DEMO OK: Rust server <- Python client, full run lifecycle persisted" && cat "$OUT"
