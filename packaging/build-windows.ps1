# M4-05 (ADR-045 §5): Windows release build + staging (zip artifact).
# Requires PowerShell 7+ and the Rust MSVC toolchain. pwsh is not
# available in this sandbox, so the packaging test suite validates this
# script STRUCTURALLY (helpers before use, staged paths, cargo
# invocations), not by execution — the live run is the release host's.

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent (Split-Path -Parent $PSCommandPath)
Set-Location $Root

# pwsh executes top-to-bottom: define helpers BEFORE first use.
function ConvertFrom-PlainTomlVersion {
    # Minimal [workspace.package] version extraction without a TOML
    # dependency: the version line sits inside the workspace table.
    $inWorkspace = $false
    foreach ($line in (Get-Content "$Root\Cargo.toml")) {
        if ($line -match '^\[workspace\.package\]') { $inWorkspace = $true; continue }
        if ($line -match '^\[') { $inWorkspace = $false }
        if ($inWorkspace -and $line -match '^version\s*=\s*"([^"]+)"') {
            return $Matches[1]
        }
    }
    return "0.1.0"
}

$TargetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $Root "target" }
$Stage = Join-Path $TargetDir "stage-windows"
$Artifact = Join-Path $TargetDir "lbap-windows.zip"
$LbapVersion = if ($env:LBAP_VERSION) { $env:LBAP_VERSION } else { ConvertFrom-PlainTomlVersion }

Write-Host "[1/4] cargo release build"
cargo build --release --bin lbap-api-server --bin lbap --bin mcp-cli
if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }

Write-Host "[2/4] stage binaries + python worker"
if (Test-Path $Stage) { Remove-Item -Recurse -Force $Stage }
New-Item -ItemType Directory -Force -Path `
    (Join-Path $Stage "bin"), (Join-Path $Stage "lib\host_worker"), (Join-Path $Stage "share\doc") | Out-Null
Copy-Item "$TargetDir\release\lbap-api-server.exe" (Join-Path $Stage "bin")
Copy-Item "$TargetDir\release\lbap.exe" (Join-Path $Stage "bin")
Copy-Item "$TargetDir\release\mcp-cli.exe" (Join-Path $Stage "bin")
Push-Location "$Root\python"
uv export --frozen --no-dev --format requirements-txt > (Join-Path $Stage "lib\host_worker\requirements.txt")
Pop-Location
Copy-Item -Recurse -Force "$Root\python\host_worker\*" (Join-Path $Stage "lib\host_worker")

Write-Host "[3/4] SBOM + notices (platform-independent)"
python packaging/gen_sbom.py --out-dir "$TargetDir\sbom"
python packaging/gen_notices.py --out "$Root\THIRD_PARTY_NOTICES.md"

Write-Host "[4/4] zip artifact"
if (Test-Path $Artifact) { Remove-Item -Force $Artifact }
Compress-Archive -Path "$Stage\*" -DestinationPath $Artifact
Write-Host "OK: $Artifact (version $LbapVersion)"
