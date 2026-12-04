#!/usr/bin/env python3
"""Probe the host/sandbox machine and write .agent/memory/ENVIRONMENT.json for LBAP v5.0."""

from __future__ import annotations

import datetime as dt
import json
import os
import platform
import shutil
import socket
import subprocess
from pathlib import Path


def run_cmd(cmd: list[str], timeout: int = 8) -> str | None:
    try:
        res = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout, check=False)
        out = (res.stdout or res.stderr).strip()
        return out.splitlines()[0] if out else f"exit={res.returncode}"
    except Exception:
        return None


def probe_tool(binary: str, version_args: list[str]) -> dict[str, str | bool | None]:
    path = shutil.which(binary)
    return {
        "installed": path is not None,
        "path": path,
        "version": run_cmd([binary, *version_args]) if path else None,
    }


def probe_linux_sandbox() -> dict[str, object]:
    if platform.system() != "Linux":
        return {"platform": platform.system(), "notes": "Non-Linux host"}
    info: dict[str, object] = {}
    for key, p in {
        "unprivileged_userns_clone": "/proc/sys/kernel/unprivileged_userns_clone",
        "apparmor_restrict_unprivileged_userns": "/proc/sys/kernel/apparmor_restrict_unprivileged_userns",
    }.items():
        path = Path(p)
        if path.exists():
            try:
                info[key] = path.read_text(encoding="utf-8").strip()
            except OSError as exc:
                info[key] = f"unreadable: {exc}"
        else:
            info[key] = "not_present"
    info["cgroup_v2"] = Path("/sys/fs/cgroup/cgroup.controllers").exists()
    for tool in ("bwrap", "podman", "docker", "nft"):
        info[tool] = probe_tool(tool, ["--version"])
    return info


def probe_local_llm_ports() -> dict[str, bool]:
    targets = {
        "lm_studio_1234": ("127.0.0.1", 1234),
        "unsloth_8000": ("127.0.0.1", 8000),
        "unsloth_8888": ("127.0.0.1", 8888),
        "ollama_11434": ("127.0.0.1", 11434),
    }
    results: dict[str, bool] = {}
    for name, (host, port) in targets.items():
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
            s.settimeout(0.35)
            results[name] = s.connect_ex((host, port)) == 0
    return results


def main() -> None:
    repo_root = Path(__file__).resolve().parent.parent
    out_path = repo_root / ".agent" / "memory" / "ENVIRONMENT.json"
    out_path.parent.mkdir(parents=True, exist_ok=True)

    specs = [
        "docs/specs/Local_Browser_Agent_Platform_PRD_v5.md",
        "docs/specs/Local_Browser_Agent_Platform_PSD_v5.md",
    ]
    env = {
        "captured_at_utc": dt.datetime.now(dt.timezone.utc).isoformat(),
        "os": {
            "system": platform.system(),
            "release": platform.release(),
            "machine": platform.machine(),
            "cpu_count": os.cpu_count(),
        },
        "toolchains": {
            "rustc": probe_tool("rustc", ["--version"]),
            "cargo": probe_tool("cargo", ["--version"]),
            "python3": probe_tool("python3", ["--version"]),
            "uv": probe_tool("uv", ["--version"]),
            "node": probe_tool("node", ["--version"]),
            "pnpm": probe_tool("pnpm", ["--version"]),
            "git": probe_tool("git", ["--version"]),
            "gh": probe_tool("gh", ["--version"]),
        },
        "media_and_browser": {
            "chromium": probe_tool("chromium", ["--version"]),
            "chromium_browser": probe_tool("chromium-browser", ["--version"]),
            "google_chrome": probe_tool("google-chrome", ["--version"]),
            "ffmpeg": probe_tool("ffmpeg", ["-version"]),
        },
        "gpu": {
            "nvidia_smi": probe_tool("nvidia-smi", ["--query-gpu=name,memory.total", "--format=csv,noheader"]),
        },
        "sandbox": probe_linux_sandbox(),
        "local_llm_ports_reachable": probe_local_llm_ports(),
        "spec_files_found": [s for s in specs if (repo_root / s).exists()],
    }

    out_path.write_text(json.dumps(env, indent=2) + "\n", encoding="utf-8")
    print(f"Wrote environment snapshot to {out_path}")
    print(json.dumps(env, indent=2))


if __name__ == "__main__":
    main()
