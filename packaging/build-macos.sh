#!/usr/bin/env bash
# M4-05 (ADR-045 §5): macOS release build + staging (tar.gz artifact;
# no .deb on macOS — the package format is platform-specific).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
STAGE="$TARGET_DIR/stage-macos"
ARTIFACT="$TARGET_DIR/lbap-macos.tar.gz"
LBAP_VERSION="${LBAP_VERSION:-$(python3 -c 'import tomllib;print(tomllib.load(open("Cargo.toml","rb"))["workspace"]["package"]["version"])')}"

echo "[1/4] cargo release build"
cargo build --release --bin lbap-api-server --bin lbap --bin mcp-cli

echo "[2/4] stage binaries + python worker"
rm -rf "$STAGE"
mkdir -p "$STAGE/bin" "$STAGE/lib/host_worker" "$STAGE/share/doc"
install -m 0755 "$TARGET_DIR/release/lbap-api-server" "$STAGE/bin/"
install -m 0755 "$TARGET_DIR/release/lbap" "$STAGE/bin/"
install -m 0755 "$TARGET_DIR/release/mcp-cli" "$STAGE/bin/"
install -m 0644 README.md "$STAGE/share/doc/" 2>/dev/null || true
(
  cd python
  uv export --frozen --no-dev --format requirements-txt > "$STAGE/lib/host_worker/requirements.txt"
)
cp -r python/host_worker/. "$STAGE/lib/host_worker/"

echo "[3/4] SBOM + notices (platform-independent)"
python3 packaging/gen_sbom.py --out-dir "$TARGET_DIR/sbom"
python3 packaging/gen_notices.py --out "$ROOT/THIRD_PARTY_NOTICES.md"
install -m 0644 "$ROOT/THIRD_PARTY_NOTICES.md" "$STAGE/share/doc/"

echo "[4/4] tar.gz artifact"
tar -czf "$ARTIFACT" -C "$STAGE" .
echo "OK: $ARTIFACT (version $LBAP_VERSION)"
