#!/usr/bin/env python3
"""Safe GitHub sync helper for chat.z.ai & autonomous agents: blocks secret leaks, runs strict checks, commits, and pushes."""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from pathlib import Path

SECRET_PATTERNS = [
    (re.compile(r"ghp_[A-Za-z0-9]{20,}"), "GitHub classic PAT"),
    (re.compile(r"github_pat_[A-Za-z0-9_]{20,}"), "GitHub fine-grained PAT"),
    (re.compile(r"sk-unsloth-[A-Za-z0-9_-]{12,}"), "Unsloth Studio API key"),
    (re.compile(r"sk-(?:proj-|live-)?[A-Za-z0-9]{24,}"), "API secret key"),
    (re.compile(r"AKIA[0-9A-Z]{16}"), "AWS Access Key ID"),
    (re.compile(r"-----BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY-----"), "Private key block"),
]

FORBIDDEN_PATHS = (
    "tool-results/",
    "__pycache__/",
    "target/",
    "node_modules/",
    ".venv/",
)


def run(cmd: list[str], cwd: Path, check: bool = True) -> subprocess.CompletedProcess[str]:
    return subprocess.run(cmd, cwd=cwd, text=True, capture_output=True, check=check)


def scan_files_for_secrets(repo_root: Path, rel_paths: list[str]) -> list[str]:
    violations: list[str] = []
    for rel in rel_paths:
        if any(rel.startswith(p) or f"/{p}" in rel for p in FORBIDDEN_PATHS):
            violations.append(f"Forbidden tracked/staged path: {rel}")
            continue
        if rel == "scripts/git_sync.py":
            continue
        full = repo_root / rel
        if not full.is_file() or full.stat().st_size > 5_000_000:
            continue
        text = full.read_text(encoding="utf-8", errors="ignore")
        for idx, line in enumerate(text.splitlines(), start=1):
            for pattern, label in SECRET_PATTERNS:
                if pattern.search(line):
                    violations.append(f"{rel}:{idx}: possible {label} detected")
    return violations


def main() -> int:
    parser = argparse.ArgumentParser(description="Secret-safe GitHub sync helper for LBAP v5.0.")
    parser.add_argument("--message", "-m", help="Commit message for staged changes.")
    parser.add_argument("--branch", default="main", help="Target branch (default: main).")
    parser.add_argument("--tag", help="Optional git tag to create & push after commit.")
    parser.add_argument("--check-only", action="store_true", help="Only verify hygiene and secret scan without committing/pushing.")
    parser.add_argument("--no-push", action="store_true", help="Commit locally without pushing to origin.")
    args = parser.parse_args()

    repo_root = Path(__file__).resolve().parent.parent

    # 1. Run strict agent_status check
    status = run([sys.executable, str(repo_root / "scripts/agent_status.py"), "--strict"], cwd=repo_root, check=False)
    print(status.stdout, end="")
    if status.returncode != 0:
        print(status.stderr, file=sys.stderr)
        return 1

    # 2. Check tracked/working files for secret leaks & forbidden sandbox paths
    if (repo_root / ".git").exists():
        run(["git", "config", "core.filemode", "false"], cwd=repo_root, check=False)
        ls_res = run(["git", "ls-files", "--cached", "--others", "--exclude-standard"], cwd=repo_root)
        candidates = [p for p in ls_res.stdout.splitlines() if p.strip()]
    else:
        candidates = [
            p.relative_to(repo_root).as_posix()
            for p in repo_root.rglob("*")
            if p.is_file() and ".git" not in p.parts
        ]

    violations = scan_files_for_secrets(repo_root, candidates)
    if violations:
        print("SECURITY/HYGIENE CHECK FAILED:", file=sys.stderr)
        for v in violations:
            print(f"  [!] {v}", file=sys.stderr)
        return 1

    print(f"Secret & path hygiene scan PASSED ({len(candidates)} files checked).")
    if args.check_only:
        return 0

    if not (repo_root / ".git").exists():
        print("ERROR: Not a git repository.", file=sys.stderr)
        return 1

    # 3. Stage & commit if there are changes
    run(["git", "add", "-A"], cwd=repo_root)
    diff = run(["git", "diff", "--cached", "--quiet"], cwd=repo_root, check=False)
    if diff.returncode != 0:
        if not args.message:
            print("ERROR: Staged changes exist; pass --message '<commit msg>'.", file=sys.stderr)
            return 1
        commit_res = run(["git", "commit", "-m", args.message], cwd=repo_root, check=False)
        if commit_res.returncode != 0:
            print(commit_res.stdout)
            print(commit_res.stderr, file=sys.stderr)
            return commit_res.returncode
        print(commit_res.stdout.strip())
    else:
        print("Working tree clean; nothing new to commit.")

    if args.tag:
        run(["git", "tag", "-f", args.tag], cwd=repo_root)
        print(f"Tagged HEAD as {args.tag}")

    if args.no_push:
        return 0

    # 4. Pull rebase & push to GitHub
    remotes = run(["git", "remote"], cwd=repo_root).stdout.split()
    if "origin" not in remotes:
        print("ERROR: No 'origin' remote configured.", file=sys.stderr)
        return 1

    run(["git", "fetch", "origin"], cwd=repo_root, check=False)
    remote_branch = run(["git", "ls-remote", "--heads", "origin", args.branch], cwd=repo_root, check=False)
    if remote_branch.returncode == 0 and remote_branch.stdout.strip():
        rebase = run(["git", "pull", "--rebase", "origin", args.branch], cwd=repo_root, check=False)
        if rebase.returncode != 0:
            print(rebase.stdout)
            print(rebase.stderr, file=sys.stderr)
            return rebase.returncode

    push_cmd = ["git", "push", "-u", "origin", args.branch]
    push_res = run(push_cmd, cwd=repo_root, check=False)
    if push_res.returncode != 0:
        print(push_res.stdout)
        print(push_res.stderr, file=sys.stderr)
        return push_res.returncode
    print(f"Pushed {args.branch} to origin successfully.")

    if args.tag:
        tag_res = run(["git", "push", "origin", args.tag, "--force"], cwd=repo_root, check=False)
        if tag_res.returncode != 0:
            print(tag_res.stderr, file=sys.stderr)
            return tag_res.returncode
        print(f"Pushed tag {args.tag} to origin successfully.")

    sha = run(["git", "rev-parse", "--short", "HEAD"], cwd=repo_root).stdout.strip()
    print(f"Latest synced commit: {sha}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
