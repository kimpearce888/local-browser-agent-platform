#!/usr/bin/env python3
"""M4-05 (ADR-045 §2): SBOM generation from `cargo metadata`.

CycloneDX 1.5 and SPDX 2.3 JSON, both derived from the RESOLVED cargo
graph — exact versions and SPDX license expressions as cargo sees
them. NOTHING is invented: a package without a license becomes
NOASSERTION (SPDX) / license-omitted (CycloneDX), never a guess.

Usage:
    python3 packaging/gen_sbom.py --out-dir target/sbom
"""
from __future__ import annotations

import argparse
import json
import subprocess
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

CYCLONDX_SPEC = "1.5"
SPDX_SPEC = "2.3"


def cargo_metadata() -> dict:
    """The resolved package graph (offline; includes license fields)."""
    out = subprocess.run(
        ["cargo", "metadata", "--format-version", "1"],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    return json.loads(out)


def workspace_members(meta: dict) -> set[str]:
    return set(meta["workspace_members"])


def cyclone_dx(meta: dict) -> dict:
    members = workspace_members(meta)
    root_name = Path(meta["workspace_root"]).name
    components = []
    for pkg in meta["packages"]:
        is_ws = pkg["id"].split("#")[0] in members or pkg["manifest_path"].startswith(
            meta["workspace_root"]
        )
        # The root package itself becomes metadata.component; member
        # crates still appear as first-party components.
        comp: dict = {
            "type": "application" if is_ws else "library",
            "name": pkg["name"],
            "version": pkg["version"],
            "bom-ref": f"cargo:{pkg['name']}@{pkg['version']}",
            "purl": f"pkg:cargo/{pkg['name']}@{pkg['version']}",
        }
        if pkg.get("license"):
            comp["licenses"] = [{"expression": pkg["license"]}]
        if pkg.get("homepage"):
            comp["homepage"] = pkg["homepage"]
        components.append(comp)
    return {
        "bomFormat": "CycloneDX",
        "specVersion": CYCLONDX_SPEC,
        "serialNumber": f"urn:uuid:{uuid.uuid4()}",
        "version": 1,
        "metadata": {
            "component": {
                "type": "application",
                "name": "local-browser-agent-platform",
                "version": _workspace_version(meta),
            },
            "properties": [
                {"name": "generator", "value": "lbap packaging/gen_sbom.py (cargo metadata)"},
            ],
        },
        "components": sorted(
            [c for c in components if c["name"] != root_name or not _is_root_pkg(meta)],
            key=lambda c: (c["name"], c["version"]),
        ),
    }


def _is_root_pkg(meta: dict) -> bool:
    # cargo metadata includes the workspace root package in `packages`
    # only when the root is itself a package; this workspace is a pure
    # virtual manifest, so there is no root package to dedupe.
    return False


def _workspace_version(meta: dict) -> str:
    # Read the [workspace.package] version from the root manifest via
    # cargo metadata's resolve info is not possible; parse the TOML.
    import tomllib

    with (ROOT / "Cargo.toml").open("rb") as fh:
        data = tomllib.load(fh)
    return data.get("workspace", {}).get("package", {}).get("version", "0.0.0")


def spdx(meta: dict) -> dict:
    members = workspace_members(meta)
    packages = []
    for i, pkg in enumerate(meta["packages"], start=1):
        is_ws = pkg["manifest_path"].startswith(meta["workspace_root"])
        packages.append(
            {
                "SPDXID": f"SPDXRef-Pkg-{pkg['name']}-{i}",
                "name": pkg["name"],
                "versionInfo": pkg["version"],
                "licenseConcluded": pkg.get("license") or "NOASSERTION",
                "licenseDeclared": pkg.get("license") or "NOASSERTION",
                # cargo always has a manifest path; express it as a
                # file URL (SPDX requires downloadLocation to be a URI
                # or NOASSERTION).
                "downloadLocation": (
                    pkg.get("homepage")
                    or pkg.get("repository")
                    or "NOASSERTION"
                ),
                "filesAnalyzed": False,
                "copyrightText": "NOASSERTION",
                "externalRefs": [
                    {
                        "referenceCategory": "PACKAGE-MANAGER",
                        "referenceType": "purl",
                        "referenceLocator": f"pkg:cargo/{pkg['name']}@{pkg['version']}",
                    }
                ],
                **({"comment": "workspace member (first-party)"} if is_ws else {}),
            }
        )
    return {
        "spdxVersion": f"SPDX-{SPDX_SPEC}",
        "dataLicense": "CC0-1.0",
        "SPDXID": "SPDXRef-DOCUMENT",
        "name": "local-browser-agent-platform",
        "documentNamespace": f"https://lbap.local/spdx/{uuid.uuid4()}",
        "creationInfo": {
            "created": __import__("datetime").datetime.now(
                __import__("datetime").timezone.utc
            ).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "creators": ["Tool: lbap-packaging-gen_sbom"],
        },
        "packages": packages,
    }


def lock_pairs() -> set[tuple[str, str]]:
    """Exact (name, version) pairs from Cargo.lock — the resolved truth.

    Cargo.lock is valid TOML; tomllib gives us every [[package]] table.
    """
    import tomllib

    with (ROOT / "Cargo.lock").open("rb") as fh:
        data = tomllib.load(fh)
    return {(p["name"], p["version"]) for p in data.get("package", [])}


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--out-dir", type=Path, default=ROOT / "target" / "sbom")
    args = ap.parse_args()
    args.out_dir.mkdir(parents=True, exist_ok=True)

    meta = cargo_metadata()
    cdx = cyclone_dx(meta)
    sdx = spdx(meta)
    (args.out_dir / "sbom.cdx.json").write_text(json.dumps(cdx, indent=2) + "\n")
    (args.out_dir / "sbom.spdx.json").write_text(json.dumps(sdx, indent=2) + "\n")

    # Self-check: every (name, version) pair exists in Cargo.lock.
    lock = lock_pairs()
    missing = [
        (p["name"], p["version"])
        for p in meta["packages"]
        if (p["name"], p["version"]) not in lock
    ]
    if missing:
        raise SystemExit(f"SBOM pairs not in Cargo.lock: {missing[:5]}")
    print(
        f"SBOM written: {len(cdx['components'])} CycloneDX components, "
        f"{len(sdx['packages'])} SPDX packages -> {args.out_dir}"
    )


if __name__ == "__main__":
    main()
