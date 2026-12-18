# check.ps1 - one-command quality gate for the product crates.
#
# Runs, in order; the first failing step aborts with a non-zero exit and
# names the step that failed:
#   1. cargo fmt --all -- --check
#   2. cargo clippy -p yq-core -p yq-platform-windows -p yq-bench
#      -p yq-app-desktop --all-targets -- -D warnings
#   3. cargo test --workspace
#
# Example (repo root):
#   powershell -ExecutionPolicy Bypass -File tools\check.ps1

$ErrorActionPreference = "Stop"

# Run from the repo root no matter where the script is invoked from.
Set-Location (Split-Path -Parent $PSScriptRoot)

function Invoke-Step {
    param(
        [string]$Name,
        [scriptblock]$Command
    )
    Write-Host ""
    Write-Host "==> $Name"
    try {
        & $Command
    } catch {
        # e.g. cargo is not on PATH at all.
        Write-Host "FAILED step: $Name"
        Write-Host $_.Exception.Message
        exit 1
    }
    if ($LASTEXITCODE -ne 0) {
        Write-Host "FAILED step: $Name (exit code $LASTEXITCODE)"
        exit $LASTEXITCODE
    }
}

Invoke-Step "cargo fmt --all -- --check" { cargo fmt --all -- --check }
Invoke-Step "cargo clippy -p yq-core -p yq-platform-windows -p yq-bench -p yq-app-desktop --all-targets -- -D warnings" { cargo clippy -p yq-core -p yq-platform-windows -p yq-bench -p yq-app-desktop --all-targets -- -D warnings }
Invoke-Step "cargo test --workspace" { cargo test --workspace }

Write-Host ""
Write-Host "All checks passed."
