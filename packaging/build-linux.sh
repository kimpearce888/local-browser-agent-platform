#!/usr/bin/env bash
# M4-05 (ADR-045 §5): Linux release build + staging + .deb.
# Exits non-zero on the first failure (set -euo pipefail) so the
# release gate never ships a half-built artifact.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
STAGE="$TARGET_DIR/stage"
DEB_OUT="${LBAP_DEB_OUT:-$TARGET_DIR/deb/lbap_${LBAP_VERSION:-0.1.0}_amd64.deb}"
ARCH="$(dpkg --print-architecture 2>/dev/null || echo amd64)"
LBAP_VERSION="${LBAP_VERSION:-$(python3 -c 'import tomllib;print(tomllib.load(open("Cargo.toml","rb"))["workspace"]["package"]["version"])')}"

echo "[1/5] cargo release build (api-server, lbap, mcp-cli)"
cargo build --release --bin lbap-api-server --bin lbap --bin mcp-cli

echo "[1b/5] build the web control plane UI (ui/dist)"
(
  cd ui
  if command -v pnpm >/dev/null 2>&1; then
    pnpm install --frozen-lockfile || pnpm install
    pnpm build
  else
    echo "pnpm missing: install node22+pnpm (corepack enable) — the UI is REQUIRED since M7-08" >&2
    exit 1
  fi
)

echo "[2/5] stage binaries + python worker + built UI"
rm -rf "$STAGE"
mkdir -p "$STAGE/usr/bin" "$STAGE/usr/lib/lbap/host_worker" "$STAGE/usr/share/doc/lbap" "$STAGE/usr/share/lbap"
install -m 0755 "$TARGET_DIR/release/lbap-api-server" "$STAGE/usr/bin/"
install -m 0755 "$TARGET_DIR/release/lbap" "$STAGE/usr/bin/"
install -m 0755 "$TARGET_DIR/release/mcp-cli" "$STAGE/usr/bin/"
# M10-06: the BUILT UI rides the package (LBAP_UI_DIST default in the
# deb env file points here).
cp -r ui/dist "$STAGE/usr/share/lbap/ui-dist"
mkdir -p "$STAGE/etc/environment.d"
printf 'LBAP_UI_DIST=/usr/share/lbap/ui-dist\n' > "$STAGE/etc/environment.d/lbap-ui.conf"
install -m 0644 README.md "$STAGE/usr/share/doc/lbap/" 2>/dev/null || printf 'Local Browser Agent Platform\n' > "$STAGE/usr/share/doc/lbap/README"
(
  cd python
  uv export --frozen --no-dev --format requirements-txt > "$STAGE/usr/lib/lbap/host_worker/requirements.txt"
)
cp -r python/host_worker/. "$STAGE/usr/lib/lbap/host_worker/"

echo "[3/5] SBOM (CycloneDX 1.5 + SPDX 2.3) + THIRD_PARTY_NOTICES.md"
python3 packaging/gen_sbom.py --out-dir "$TARGET_DIR/sbom"
python3 packaging/gen_notices.py --out "$ROOT/THIRD_PARTY_NOTICES.md"
install -m 0644 "$ROOT/THIRD_PARTY_NOTICES.md" "$STAGE/usr/share/doc/lbap/"
install -m 0644 "$TARGET_DIR/sbom/sbom.cdx.json" "$STAGE/usr/share/doc/lbap/"
install -m 0644 "$TARGET_DIR/sbom/sbom.spdx.json" "$STAGE/usr/share/doc/lbap/"

echo "[4/5] build .deb (dpkg-deb-verified)"
python3 packaging/build_deb.py --stage "$STAGE" --out "$DEB_OUT" --version "$LBAP_VERSION" --architecture "$ARCH"

echo "[5/5] verify with the REAL Debian backend"
dpkg-deb --info "$DEB_OUT" > /dev/null
dpkg-deb --contents "$DEB_OUT" > /dev/null
echo "OK: $DEB_OUT"
