#!/usr/bin/env python3
"""Validate LBAP v5.0 autonomous agent state, specs, traceability, and zero-stub hygiene."""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

REQUIRED_FILES = [
    "AGENTS.md",
    "CLAUDE.md",
    "README.md",
    "START_PROMPT_CHAT_Z_AI.md",
    "docs/specs/Local_Browser_Agent_Platform_PRD_v5.md",
    "docs/specs/Local_Browser_Agent_Platform_PSD_v5.md",
    ".agent/state/TODO.md",
    ".agent/state/PROGRESS.md",
    ".agent/state/COMPLETED.md",
    ".agent/state/PENDING.md",
    ".agent/state/HANDOVER.md",
    ".agent/state/TRACEABILITY.json",
    ".agent/memory/MEMORY.md",
    ".agent/memory/ARCHITECTURE_INVARIANTS.md",
    ".agent/memory/DECISION_LOG.md",
    ".agent/memory/RESEARCH_NOTES.md",
    ".agent/memory/PITFALLS_AND_FIXES.md",
    ".github/workflows/ci.yml",
]

FORBIDDEN_STUB_PATTERNS = [
    (re.compile(r"\btodo!\s*\("), "Rust todo!() macro"),
    (re.compile(r"\bunimplemented!\s*\("), "Rust unimplemented!() macro"),
    (re.compile(r"\braise\s+NotImplementedError\b"), "Python NotImplementedError"),
    (re.compile(r"TODO:\s*implement", re.IGNORECASE), "TODO: implement placeholder"),
    (re.compile(r"coming soon", re.IGNORECASE), "Coming soon placeholder"),
]

SCAN_DIRS = ["crates", "python", "ui/src", "apps"]
SCAN_EXTS = {".rs", ".py", ".ts", ".tsx", ".js", ".jsx"}


def parse_todo(todo_path: Path) -> dict[str, int]:
    counts = {"done": 0, "in_progress": 0, "pending": 0, "blocked": 0}
    for line in todo_path.read_text(encoding="utf-8").splitlines():
        s = line.strip()
        if s.startswith("- [x] "):
            counts["done"] += 1
        elif s.startswith("- [~] "):
            counts["in_progress"] += 1
        elif s.startswith("- [ ] "):
            counts["pending"] += 1
        elif s.startswith("- [!] "):
            counts["blocked"] += 1
    return counts


def scan_stubs(repo_root: Path) -> list[str]:
    findings: list[str] = []
    for rel_dir in SCAN_DIRS:
        base = repo_root / rel_dir
        if not base.exists():
            continue
        for path in base.rglob("*"):
            if not path.is_file() or path.suffix not in SCAN_EXTS:
                continue
            if any(part in {"target", "node_modules", ".venv", "__pycache__", "dist"} for part in path.parts):
                continue
            text = path.read_text(encoding="utf-8", errors="ignore")
            for idx, line in enumerate(text.splitlines(), start=1):
                for regex, label in FORBIDDEN_STUB_PATTERNS:
                    if regex.search(line):
                        findings.append(f"{path.relative_to(repo_root)}:{idx}: {label} -> {line.strip()}")
    return findings


def main() -> int:
    parser = argparse.ArgumentParser(description="Check LBAP v5.0 agent workspace health.")
    parser.add_argument("--strict", action="store_true", help="Fail with exit code 1 on missing files or stubs.")
    args = parser.parse_args()

    repo_root = Path(__file__).resolve().parent.parent
    errors: list[str] = []

    for rel in REQUIRED_FILES:
        if not (repo_root / rel).exists():
            errors.append(f"Missing required file: {rel}")

    skills = sorted((repo_root / ".claude" / "skills").glob("*/SKILL.md"))
    todo_counts = parse_todo(repo_root / ".agent" / "state" / "TODO.md") if (repo_root / ".agent" / "state" / "TODO.md").exists() else {}

    trace_path = repo_root / ".agent" / "state" / "TRACEABILITY.json"
    trace_summary: dict[str, int] = {}
    if trace_path.exists():
        try:
            data = json.loads(trace_path.read_text(encoding="utf-8"))
            for req in data.get("requirements", []):
                st = req.get("status", "unknown")
                trace_summary[st] = trace_summary.get(st, 0) + 1
        except json.JSONDecodeError as exc:
            errors.append(f"Invalid JSON in TRACEABILITY.json: {exc}")

    stub_findings = scan_stubs(repo_root)

    print("=== LBAP v5.0 Autonomous Agent Status ===")
    print(f"Skills loaded:        {len(skills)}")
    print(f"TODO counts:          {todo_counts}")
    print(f"Traceability counts:  {trace_summary}")
    print(f"Stub scan findings:   {len(stub_findings)}")

    if stub_findings:
        print("\nForbidden stubs/placeholders detected:")
        for item in stub_findings[:50]:
            print(f"  - {item}")
        if args.strict:
            errors.append(f"Found {len(stub_findings)} forbidden stub(s) in strict mode.")

    if errors:
        print("\nERRORS:")
        for err in errors:
            print(f"  [!] {err}")
        return 1

    print("\nStatus check PASSED.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
