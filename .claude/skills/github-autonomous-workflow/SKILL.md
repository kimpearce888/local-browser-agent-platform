---
name: github-autonomous-workflow
description: Operate reliably with GitHub as the single source of truth from ephemeral cloud sandboxes like chat.z.ai Agent Mode, with secret-safe authentication, clean commits, CI checks, and zero lost work.
---

# Skill: GitHub Autonomous Workflow (`chat.z.ai` + GitHub)

## 1. Ephemeral Sandbox Reality
In `chat.z.ai` Agent Mode (and similar cloud coding agents), every new user turn may run in a freshly provisioned container. **Anything not pushed to GitHub (`origin main`) can be lost.**

## 2. Secret-Safe GitHub Authentication
NEVER embed a Personal Access Token (PAT) in tracked files, `.agent/` logs, `HANDOVER.md`, or commit messages, and NEVER echo it to stdout.

Configure authentication safely per session using an in-memory askpass helper outside the git repo:
```bash
export GITHUB_TOKEN="<token_from_user_prompt>"
cat <<'EOF' > /tmp/git-askpass.sh
#!/bin/sh
case "$1" in
  *Username*) echo "x-access-token" ;;
  *Password*) echo "$GITHUB_TOKEN" ;;
esac
EOF
chmod 700 /tmp/git-askpass.sh
export GIT_ASKPASS=/tmp/git-askpass.sh
export GIT_TERMINAL_PROMPT=0
```
Keep `origin` clean (`https://github.com/<user>/<repo>.git` with NO token embedded in `.git/config`).

## 3. Turn-Start Sync Protocol
At the beginning of EVERY turn:
```bash
git config core.filemode false
git config user.name "LBAP Autonomous Agent"
git config user.email "agent@lbap.local"
git fetch origin
git pull --rebase origin main
python3 scripts/agent_status.py
```

## 4. Atomic Commit & Push Protocol
After EVERY completed atomic task AND before ending EVERY turn:
1. Update `.agent/state/TODO.md`, `PROGRESS.md`, `COMPLETED.md`, `PENDING.md`, `TRACEABILITY.json`, and overwrite `.agent/state/HANDOVER.md`.
2. Run:
   ```bash
   python3 scripts/git_sync.py --message "feat(m1-03): implement rust-owned chromium supervisor"
   ```
   `scripts/git_sync.py` automatically:
   - Verifies NO secret patterns (`ghp_`, `github_pat_`, `sk-`, `AKIA`) are staged.
   - Verifies NO `tool-results/`, `__pycache__/`, `target/`, or `.venv/` files are staged.
   - Runs `python3 scripts/agent_status.py --strict`.
   - Commits cleanly, rebases on `origin main` if needed, and pushes to GitHub.
3. On passing a Milestone Gate, tag and push:
   ```bash
   python3 scripts/git_sync.py --message "chore(m1): complete milestone 1 gate with evidence" --tag m1-verified
   ```
