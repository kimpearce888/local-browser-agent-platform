#!/usr/bin/env python3
"""M4-05 (ADR-045 §1): REAL Debian binary package builder.

Assembles the exact structure dpkg-deb reads: an `ar` archive with
`debian-binary` ("2.0\\n"), `control.tar.gz` (control file + maintainer
scripts), `data.tar.gz` (the staged tree). The ar member writer is
hand-rolled because the format is trivial (60-byte ASCII headers,
even-padded members) — and then the OUTPUT is validated by the REAL
Debian backend (`dpkg-deb --info` / `--contents`), which is the
stronger property than delegating the build to dpkg-deb itself.

Input: a STAGING DIRECTORY produced by packaging/build-linux.sh
(binaries under usr/bin/, data under usr/lib/lbap/ + usr/share/doc/lbap/).
Usage:
    python3 packaging/build_deb.py --stage target/stage --out target/deb \
        --version 0.1.0
"""
from __future__ import annotations

import argparse
import gzip
import io
import os
import struct
import subprocess
import tarfile
from pathlib import Path

DEB_PACKAGE = "lbap"


def ar_header(name: str, size: int) -> bytes:
    """A 60-byte ar member header (SysV/GNU common subset)."""
    if len(name) > 15:
        raise ValueError("ar member name too long for plain header: " + name)
    return b"".join(
        [
            name.ljust(16).encode("ascii"),
            b"0".ljust(12),  # mtime (0 keeps the build reproducible-ish)
            b"0".ljust(6),  # uid
            b"0".ljust(6),  # gid
            b"100644".ljust(8),
            str(size).encode("ascii").ljust(10),
            b"\x60\x0a",  # "`\n" magic
        ]
    )


def write_ar(path: Path, members: list[tuple[str, bytes]]) -> None:
    with path.open("wb") as fh:
        fh.write(b"!<arch>\n")
        for name, data in members:
            fh.write(ar_header(name, len(data)))
            fh.write(data)
            if len(data) % 2:
                fh.write(b"\n")


def make_control_tar(control_text: str, postinst: str | None) -> bytes:
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz", format=tarfile.GNU_FORMAT) as tf:
        def add(name: str, payload: bytes, mode: int) -> None:
            info = tarfile.TarInfo(name=name)
            info.size = len(payload)
            info.mode = mode
            info.mtime = 0
            tf.addfile(info, io.BytesIO(payload))

        add("./control", control_text.encode(), 0o644)
        if postinst:
            add("./postinst", postinst.encode(), 0o755)
    return buf.getvalue()


def make_data_tar(stage: Path) -> bytes:
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz", format=tarfile.GNU_FORMAT) as tf:
        for p in sorted(stage.rglob("*")):
            if not p.is_file():
                continue
            rel = p.relative_to(stage)
            info = tarfile.TarInfo(name=str(Path("./") / rel))
            info.size = p.stat().st_size
            info.mode = 0o755 if p.suffix == "" and os.access(p, os.X_OK) else 0o644
            info.mtime = 0
            tf.addfile(info, p.open("rb"))
    return buf.getvalue()


def build_control(
    version: str,
    architecture: str,
    description: str,
    depends: str,
    maintainer: str,
) -> str:
    fields = [
        f"Package: {DEB_PACKAGE}",
        f"Version: {version}",
        f"Architecture: {architecture}",
        f"Maintainer: {maintainer}",
        f"Depends: {depends}",
        "Section: utils",
        "Priority: optional",
        f"Description: {description.splitlines()[0]}",
    ]
    long = description.splitlines()[1:]
    for i, line in enumerate(long):
        fields.append((" " + line) if line else " .")
    return "\n".join(fields) + "\n"


def build_deb(
    stage: Path,
    out_path: Path,
    version: str,
    architecture: str = "amd64",
    description: str = (
        "Local-first browser agent platform: runs browser-use agents with "
        "human handoff, durable sessions/workspaces, split-plane egress "
        "policy, and approval-gated payments.\n"
        " Ships lbap-api-server, lbap and mcp-cli plus the Python host worker."
    ),
    depends: str = "libc6 (>= 2.34), ca-certificates",
    maintainer: str = "LBAP Developers <lbap@local>",
) -> Path:
    if not stage.is_dir():
        raise SystemExit(f"stage directory missing: {stage}")
    if not any(stage.rglob("*")):
        raise SystemExit(f"stage directory is empty: {stage}")

    control_text = build_control(version, architecture, description, depends, maintainer)
    postinst = "#!/bin/sh\nset -e\n# ldconfig for bundled libs is unnecessary; exit cleanly.\nexit 0\n"
    write_ar(
        out_path,
        [
            ("debian-binary", b"2.0\n"),
            ("control.tar.gz", make_control_tar(control_text, postinst)),
            ("data.tar.gz", make_data_tar(stage)),
        ],
    )
    return out_path


def dpkg_deb_info(deb: Path) -> str:
    return subprocess.run(
        ["dpkg-deb", "--info", str(deb)],
        check=True,
        capture_output=True,
        text=True,
    ).stdout


def dpkg_deb_contents(deb: Path) -> str:
    return subprocess.run(
        ["dpkg-deb", "--contents", str(deb)],
        check=True,
        capture_output=True,
        text=True,
    ).stdout


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--stage", type=Path, required=True)
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--version", default="0.1.0")
    ap.add_argument("--architecture", default="amd64")
    args = ap.parse_args()
    args.out.parent.mkdir(parents=True, exist_ok=True)
    deb = build_deb(args.stage, args.out, args.version, args.architecture)
    info = dpkg_deb_info(deb)
    if f"Package: {DEB_PACKAGE}" not in info:
        raise SystemExit("dpkg-deb could not read back the control file")
    print(f".deb written and dpkg-deb-verified: {deb}")


if __name__ == "__main__":
    main()
