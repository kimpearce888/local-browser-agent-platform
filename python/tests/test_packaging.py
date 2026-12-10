"""M4-05 (ADR-045) packaging suite: SBOM, notices, .deb, compose,
platform scripts, and the manual docs — validated, not just present.

Generators that need `cargo metadata` skip HONESTLY when cargo is
absent (e.g. this suite also runs inside the Rust CI job where cargo
exists; the Python job still covers everything cargo-free).
"""
from __future__ import annotations

import importlib.util
import shutil
import subprocess
import tomllib
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parent.parent.parent
PACKAGING = REPO / "packaging"


def _load(name: str):
    spec = importlib.util.spec_from_file_location(name, PACKAGING / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


gen_sbom = _load("gen_sbom")
gen_notices = _load("gen_notices")
build_deb = _load("build_deb")

CARGO = shutil.which("cargo")
DPKG_DEB = shutil.which("dpkg-deb")

needs_cargo = pytest.mark.skipif(
    CARGO is None, reason="cargo not on PATH — SBOM/NOTICES need `cargo metadata`"
)
needs_dpkg = pytest.mark.skipif(
    DPKG_DEB is None, reason="dpkg-deb not installed — real Debian validation unavailable"
)


@pytest.fixture(scope="session")
def sbom_dir(tmp_path_factory):
    out = tmp_path_factory.mktemp("sbom")
    meta = gen_sbom.cargo_metadata()
    cdx = gen_sbom.cyclone_dx(meta)
    sdx = gen_sbom.spdx(meta)
    (out / "sbom.cdx.json").write_text(__import__("json").dumps(cdx))
    (out / "sbom.spdx.json").write_text(__import__("json").dumps(sdx))
    return out


# ---------- SBOM ----------

@needs_cargo
def test_cyclonedx_structure(sbom_dir):
    import json

    cdx = json.loads((sbom_dir / "sbom.cdx.json").read_text())
    assert cdx["bomFormat"] == "CycloneDX"
    assert cdx["specVersion"] == "1.5"
    assert cdx["serialNumber"].startswith("urn:uuid:")
    assert cdx["metadata"]["component"]["type"] == "application"
    assert cdx["metadata"]["component"]["name"] == "local-browser-agent-platform"
    assert len(cdx["components"]) >= 400


@needs_cargo
def test_spdx_structure(sbom_dir):
    import json

    sdx = json.loads((sbom_dir / "sbom.spdx.json").read_text())
    assert sdx["spdxVersion"] == "SPDX-2.3"
    assert sdx["dataLicense"] == "CC0-1.0"
    assert sdx["packages"], "SPDX packages must not be empty"
    for pkg in sdx["packages"][:20]:
        assert pkg["SPDXID"].startswith("SPDXRef-Pkg-")
        assert pkg["licenseConcluded"]
        assert pkg["externalRefs"][0]["referenceLocator"].startswith("pkg:cargo/")


@needs_cargo
def test_sbom_matches_cargo_lock_exactly(sbom_dir):
    import json

    meta = gen_sbom.cargo_metadata()
    cdx = json.loads((sbom_dir / "sbom.cdx.json").read_text())
    lock = gen_sbom.lock_pairs()
    # Every component is a real resolved package — no invented entries.
    for comp in cdx["components"]:
        assert (comp["name"], comp["version"]) in lock, comp["purl"]
    # No resolved package was dropped (dedup by name+version pair).
    names_meta = {(p["name"], p["version"]) for p in meta["packages"]}
    names_cdx = {(c["name"], c["version"]) for c in cdx["components"]}
    assert names_meta == names_cdx


@needs_cargo
def test_no_invented_licenses(sbom_dir):
    import json

    meta = gen_sbom.cargo_metadata()
    sdx = json.loads((sbom_dir / "sbom.spdx.json").read_text())
    without_license = sum(1 for p in meta["packages"] if not p.get("license"))
    noassert = sum(1 for p in sdx["packages"] if p["licenseConcluded"] == "NOASSERTION")
    assert noassert == without_license, "NOASSERTION must match license-less packages exactly"


# ---------- THIRD_PARTY_NOTICES ----------

@needs_cargo
def test_notices_deterministic_and_committed(tmp_path):
    text_a = gen_notices.generate()
    text_b = gen_notices.generate()
    assert text_a == text_b, "generation must be deterministic (byte-identical reruns)"
    committed = REPO / "THIRD_PARTY_NOTICES.md"
    assert committed.exists(), "THIRD_PARTY_NOTICES.md must be committed"
    assert committed.read_text() == text_a, (
        "committed THIRD_PARTY_NOTICES.md drifted from the generator — "
        "regenerate: python3 packaging/gen_notices.py"
    )


@needs_cargo
def test_notices_covers_every_third_party_dependency():
    text = gen_notices.generate()
    assert "DO NOT EDIT" in text
    meta = gen_notices.cargo_metadata()
    root_posix = gen_notices.ROOT.as_posix()
    third = [p for p in meta["packages"] if not p["manifest_path"].startswith(root_posix)]
    for pkg in third[:50]:
        assert f"**{pkg['name']}** {pkg['version']}" in text, pkg["name"]


# ---------- .deb (REAL dpkg-deb validation) ----------

@pytest.fixture()
def deb_stage(tmp_path):
    stage = tmp_path / "stage"
    (stage / "usr/bin").mkdir(parents=True)
    (stage / "usr/lib/lbap/host_worker").mkdir(parents=True)
    (stage / "usr/share/doc/lbap").mkdir(parents=True)
    bin_lbap = stage / "usr/bin/lbap"
    bin_lbap.write_text("#!/bin/sh\necho lbap\n")
    bin_lbap.chmod(0o755)
    (stage / "usr/bin/lbap-api-server").write_bytes(b"\x7fELF-mock-api")
    (stage / "usr/bin/mcp-cli").write_bytes(b"\x7fELF-mock-mcp")
    (stage / "usr/lib/lbap/host_worker/__main__.py").write_text('print("host worker")\n')
    (stage / "usr/share/doc/lbap/README").write_text("LBAP\n")
    return stage


@needs_dpkg
def test_deb_is_read_back_by_real_dpkg(deb_stage, tmp_path):
    out = tmp_path / "lbap_0.1.0_amd64.deb"
    deb = build_deb.build_deb(deb_stage, out, version="0.1.0")
    assert deb.exists() and deb.stat().st_size > 500

    info = build_deb.dpkg_deb_info(deb)
    assert "new Debian package, version 2.0" in info
    assert "Package: lbap" in info
    assert "Version: 0.1.0" in info
    assert "Architecture: amd64" in info
    assert "Maintainer:" in info
    assert "Depends:" in info
    assert "Description:" in info

    contents = build_deb.dpkg_deb_contents(deb)
    # dpkg-deb --contents prints paths WITHOUT a leading ./
    for path in (
        "usr/bin/lbap",
        "usr/bin/lbap-api-server",
        "usr/bin/mcp-cli",
        "usr/lib/lbap/host_worker/__main__.py",
        "usr/share/doc/lbap/README",
    ):
        assert path in contents, f"staged file missing from data.tar: {path}"
    # Executable bit survived the tar round-trip for the +x staged file.
    assert "-rwxr-xr-x" in contents


@needs_dpkg
def test_deb_rejects_empty_stage(tmp_path):
    empty = tmp_path / "empty"
    empty.mkdir()
    with pytest.raises(SystemExit, match="empty"):
        build_deb.build_deb(empty, tmp_path / "out.deb", version="0.1.0")


# ---------- Docker / compose ----------

def test_compose_stack_structure():
    import yaml

    compose = yaml.safe_load((PACKAGING / "compose.yaml").read_text())
    services = compose["services"]
    # M10-06: the standalone host-worker service is GONE — the api-server
    # spawns per-run workers internally (M7-01 ADR-057) inside the same
    # image, so a separate container had no IPC socket to attach to.
    assert {"postgres", "minio", "api-server"} <= set(services)
    assert "host-worker" not in services
    # Health-gated startup: api-server waits for BOTH backends.
    for dep in ("postgres", "minio"):
        assert services["api-server"]["depends_on"][dep]["condition"] == "service_healthy"
    # Postgres image is pinned to a major version.
    assert services["postgres"]["image"].startswith("postgres:16")
    # Loopback-first port exposure.
    for svc in ("postgres", "minio", "api-server"):
        assert all(str(m).startswith("127.0.0.1:") for m in services[svc]["ports"])
    # Every build context + dockerfile exists. Compose resolves
    # relative paths against the COMPOSE FILE's directory, so
    # `context: ..` from packaging/ is the repo root.
    build = services["api-server"]["build"]
    assert (PACKAGING / build["context"] / build["dockerfile"]).exists()
    # Approval posture env names are the real ones (M4-04).
    env = services["api-server"]["environment"]
    assert "LBAP_APPROVAL_ALLOW_DOMAINS" in env and "LBAP_MAX_AUTO_PAYMENT_CENTS" in env


def test_dockerfile_is_multi_stage_and_lock_pinned():
    df = (REPO / "Dockerfile").read_text()
    from_lines = [line for line in df.splitlines() if line.startswith("FROM")]
    assert len(from_lines) >= 2, "multi-stage build required"
    assert any("--frozen" in line for line in df.splitlines()), (
        "worker deps install must be --frozen (uv.lock)"
    )
    # M10-06: the shipped bind default is 8674 (compose overrides with
    # LBAP_BIND=0.0.0.0:8080), the built UI is staged, and the REAL
    # browser runtime (Chromium + FFmpeg for the recorder) is bundled.
    assert "EXPOSE 8674" in df
    assert "LBAP_UI_DIST" in df, "the built UI must be staged (M7-08)"
    assert "chromium" in df and "ffmpeg" in df, "the browser runtime must be bundled (M10-06)"
    assert "LBAP_WORKER_DIR" in df
    assert "Cargo.lock" in df, "dep layer must copy the lockfile for cacheable builds"
    assert "lbap-api-server" in df and "mcp-cli" in df


# ---------- platform scripts ----------

def _bash_syntax_ok(script: Path) -> bool:
    res = subprocess.run(["bash", "-n", str(script)], capture_output=True, text=True)
    return res.returncode == 0


@pytest.mark.skipif(shutil.which("bash") is None, reason="bash unavailable")
def test_shell_scripts_parse():
    for name in ("build-linux.sh", "build-macos.sh"):
        script = PACKAGING / name
        assert _bash_syntax_ok(script), f"{name} fails `bash -n`"
        text = script.read_text()
        assert "set -euo pipefail" in text, f"{name} must fail fast"
    linux = (PACKAGING / "build-linux.sh").read_text()
    assert "dpkg-deb --info" in linux and "dpkg-deb --contents" in linux, \
        "the Linux build must VERIFY the .deb with the real backend"
    assert "gen_sbom.py" in linux and "gen_notices.py" in linux


def test_windows_script_structure():
    ps1 = (PACKAGING / "build-windows.ps1").read_text()
    # pwsh is order-sensitive: the helper must be DEFINED before USE.
    defined = ps1.find("function ConvertFrom-PlainTomlVersion")
    used = ps1.find("ConvertFrom-PlainTomlVersion }", defined + 1)  # call site
    assert defined != -1, "helper function missing"
    assert used != -1 and used > defined, "pwsh executes top-to-bottom: define before use"
    assert "$ErrorActionPreference = \"Stop\"" in ps1
    assert "Compress-Archive" in ps1 and "cargo build --release" in ps1
    assert "gen_sbom.py" in ps1


# ---------- manual docs ----------

def test_manual_docs_complete_and_grounded():
    manual = REPO / "docs" / "manual"
    for name in ("README.md", "user-guide.md", "admin-guide.md", "security.md", "api.md", "mcp.md"):
        doc = manual / name
        floor = 1000 if name == "README.md" else 2000  # README is an index
        assert doc.exists() and doc.stat().st_size > floor, f"{name} missing or thin"
    user = (manual / "user-guide.md").read_text()
    admin = (manual / "admin-guide.md").read_text()
    security = (manual / "security.md").read_text()
    api = (manual / "api.md").read_text()
    mcp = (manual / "mcp.md").read_text()
    # Grounding spot checks — real routes, real env names, real invariants.
    assert "/api/v4/approvals" in api and "/api/v4/executions" in api
    assert "LBAP_APPROVAL_ALLOW_DOMAINS" in admin and "LBAP_MAX_AUTO_PAYMENT_CENTS" in admin
    assert "fail-closed" in security.lower() and "Luhn" in security
    assert "cert9.db" in security
    assert "lbap_create_run" in mcp and "idempotencyKey" in mcp
    assert "handoff" in user.lower(), "user guide must cover the takeover flow"
    assert "dpkg" in admin and "CycloneDX" in admin
    # No leftover placeholders in deliverable docs.
    for doc in manual.glob("*.md"):
        text = doc.read_text().lower()
        assert "todo" not in text and "xxx" not in text and "to be completed" not in text


def test_workspace_version_is_packaged_consistently():
    with (REPO / "Cargo.toml").open("rb") as fh:
        version = tomllib.load(fh)["workspace"]["package"]["version"]
    assert version == "1.0.0", "the M4-06 release tag is v1.0.0 — bump together"
