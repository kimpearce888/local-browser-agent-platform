#!/usr/bin/env bash
# GATE 4 evidence battery: every verification command from the acceptance
# checklist, in order, with a PASS/FAIL roll-up. Writes /tmp/gates-battery.log.
set -u
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
LOG=/tmp/gates-battery.log
: > "$LOG"

run() { # run <label> <cmd...>
  local label="$1"; shift
  echo "=== GATE $label ===" | tee -a "$LOG"
  if "$@" >>"$LOG" 2>&1; then
    echo "PASS $label" | tee -a "$LOG"
  else
    echo "FAIL $label" | tee -a "$LOG"
  fi
}

run "cargo-fmt"      cargo fmt --all -- --check
run "cargo-clippy"   cargo clippy --workspace --all-targets -- -D warnings
run "cargo-test"     cargo test --workspace
run "python-ruff"    bash -lc 'cd python && uv run --frozen ruff check .'
run "python-pytest"  bash -lc 'cd python && uv run --frozen pytest -v'
run "ui-typecheck"   bash -lc 'cd ui && npm run typecheck'
run "ui-lint"        bash -lc 'cd ui && npm run lint'
run "ui-test"        bash -lc 'cd ui && npm run test'
run "ui-build"       bash -lc 'cd ui && npm run build'
run "agent-status"   python3 scripts/agent_status.py --strict

echo "--- ROLL-UP ---" | tee -a "$LOG"
# The log ACCUMULATES across rounds (tee -a): count each gate's LATEST
# result only — a gate fixed after an earlier round is not a failure.
latest=$(grep -E '^(PASS|FAIL) ' "$LOG" | awk '{print $2}' | awk '!seen[$0]++' || true)
result=$(grep -E '^(PASS|FAIL) ' "$LOG" | awk '{if ($2 in last) delete seen[$2]; last[$2]=$1} END {for (g in last) print last[g]" "g}')
pass=$(printf '%s\n' "$result" | grep -c '^PASS' || true)
fail=$(printf '%s\n' "$result" | grep -c '^FAIL' || true)
printf '%s\n' "$result" | tee -a "$LOG"
echo "GATES: $pass PASS / $fail FAIL" | tee -a "$LOG"
[ "$fail" -eq 0 ]
