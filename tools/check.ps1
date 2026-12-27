# check.ps1 - one-command quality gate for the product crates.
#
# Runs, in order; the first failing step aborts with a non-zero exit and
# names the step that failed:
#   1. cargo fmt --all -- --check
#   2. cargo clippy -p yq-core -p yq-server -p yq-platform-windows
#      -p yq-bench -p yq-app-desktop -p yq-ffi -p yq-service -p yq-cli
#      --all-targets -- -D warnings
#   3. cargo clippy -p yq-core -p yq-server --all-targets --features testutil -- -D warnings
#   4. cargo clippy -p yq-core --all-targets --features opus -- -D warnings
#   5. cargo test --workspace
#   6. cargo test -p yq-core --features opus
#   7. cargo test --release -p yq-core --test end_to_end_loopback
#      --test impaired_stream --test adaptation --test keyframe_patience
#      --test fec_stream
#   8. cargo test --release -p yq-core --features testutil --lib
#   9. the parser fuzz with a million rounds (YQ_FUZZ_ROUNDS)
#
# Steps 4 and 6 exist since plan 2C: the Opus codec builds libopus from
# source (CMake) and its implementation tests only run under
# --features opus — this is the gate that runs them on Windows. Non-Windows
# targets never build libopus and never run these steps.

# Step 7 exists because those suites assert their bounds (290 frames, 40 ms
# a frame, 5 ms RTT; what the impaired link and the adaptation deliver) in
# release builds only: a debug build is an order of magnitude slower, and on
# a loaded machine its failures were the scheduler's. The default suites
# still check the facts those bounds rest on; this step is where the bounds
# themselves are enforced. Step 8 exists because the lib's release-only
# link bound (the 5 ms per-packet lateness pin in the impaired link) is
# compiled out of every debug step and no other release step runs the
# lib, so this is the only step where it executes. Step 9 is the
# same fuzz the default suites run (50 000 rounds), twenty times longer,
# and honours a pre-set YQ_FUZZ_ROUNDS (default 1 000 000). Tests that
# need a desktop session or a GPU are `#[ignore]`d and do not run here.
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
Invoke-Step "cargo clippy -p yq-core -p yq-server -p yq-platform-windows -p yq-bench -p yq-app-desktop -p yq-ffi -p yq-service -p yq-cli --all-targets -- -D warnings" { cargo clippy -p yq-core -p yq-server -p yq-platform-windows -p yq-bench -p yq-app-desktop -p yq-ffi -p yq-service -p yq-cli --all-targets -- -D warnings }
Invoke-Step "cargo clippy -p yq-core -p yq-server --all-targets --features testutil -- -D warnings" { cargo clippy -p yq-core -p yq-server --all-targets --features testutil -- -D warnings }
Invoke-Step "cargo clippy -p yq-core --all-targets --features opus -- -D warnings" { cargo clippy -p yq-core --all-targets --features opus -- -D warnings }
# Avoid MSVC link.exe LNK1102 PDB OOM when linking 40+ workspace test binaries in parallel.
$env:CARGO_PROFILE_TEST_DEBUG = if ($env:CARGO_PROFILE_TEST_DEBUG) { $env:CARGO_PROFILE_TEST_DEBUG } else { "0" }
Invoke-Step "cargo test --workspace" { cargo test -j 4 --workspace }
Invoke-Step "cargo test -p yq-core --features opus" { cargo test -p yq-core --no-fail-fast --features opus }
Invoke-Step "cargo test --release -p yq-core (the suites whose bounds are release-only)" { cargo test --release -p yq-core --no-fail-fast --test end_to_end_loopback --test impaired_stream --test adaptation --test keyframe_patience --test fec_stream }
Invoke-Step "cargo test --release -p yq-core --features testutil --lib (the lib's release-only link bound)" { cargo test --release -p yq-core --features testutil --lib }
$env:YQ_FUZZ_ROUNDS = if ($env:YQ_FUZZ_ROUNDS) { $env:YQ_FUZZ_ROUNDS } else { "1000000" }
Invoke-Step "parser fuzz, $env:YQ_FUZZ_ROUNDS rounds" { cargo test -p yq-core --test parse_fuzz }

Write-Host ""
Write-Host "All checks passed."
