# run-phase1a-bench.ps1 - the phase 1A measurement suite (Task 18).
#
# Builds the release binaries, then runs the four yq-bench commands from
# the plan, in the plan's order. yq-bench itself waits for a quiet window
# before each measurement (capped at 45 minutes); this script does not
# wait again and adds nothing to that wait.
#
# Every command's output goes to the console and to a log file under
# docs\bench\reports\logs\. All four commands run even when a --check
# misses its threshold: a miss is a result to record, not a reason to
# skip the rest. A failed build aborts immediately.
#
# Exit code:
#   0 - every command ran, no --check missed
#   1 - the build failed, a command failed for a non-threshold reason,
#       or a --check command missed its threshold
#
# -BuildOnly stops after the release build (exit 0 when it succeeded): it
# exercises the script's plumbing - cargo lookup, build, logging - without
# running a single measurement.
#
# Example (repo root):
#   powershell -NoProfile -ExecutionPolicy Bypass -File tools\run-phase1a-bench.ps1
#   powershell -NoProfile -ExecutionPolicy Bypass -File tools\run-phase1a-bench.ps1 -BuildOnly
#
# ASCII only, no BOM (PowerShell 5.1 reads it under the system code page).

param([switch]$BuildOnly)

$ErrorActionPreference = "Stop"

# A shell started by a tool can carry the user PATH entry unexpanded
# (%USERPROFILE%\.cargo\bin, literally); PowerShell does not expand it, so
# cargo would not be found. Put the cargo bin directory in front explicitly.
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE ".cargo" }
$cargoBin = Join-Path $cargoHome "bin"
$cargoExe = Join-Path $cargoBin "cargo.exe"
if (-not (Test-Path $cargoExe)) {
    Write-Host "FAILED: cargo.exe not found at $cargoExe (set CARGO_HOME, or add cargo to PATH)."
    exit 1
}
$env:PATH = "$cargoBin;$env:PATH"

# Resolve everything from the script's own location, not the caller's
# current directory, and run from the repo root so the relative --out
# paths land in this repository's docs\bench\reports\.
$repoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $repoRoot

# The target directory follows CARGO_TARGET_DIR when the caller sets it and
# the repository's target\ otherwise: a caller that sets the variable must
# get the binaries it built. (The plan builds every worktree into its own
# target\ directory; the lane running this script points the variable there.)
$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $repoRoot "target" }

$reportsDir = Join-Path $repoRoot "docs\bench\reports"
$logsDir = Join-Path $reportsDir "logs"
New-Item -ItemType Directory -Force -Path $reportsDir | Out-Null
New-Item -ItemType Directory -Force -Path $logsDir | Out-Null

$exe = Join-Path $targetDir "release\yq-bench.exe"

# Runs one command through cmd so its stderr is merged into the piped
# stdout (one reader, no deadlock, and under $ErrorActionPreference = "Stop"
# no stderr line of a native command can become a terminating error when
# this script's own stderr is redirected), streams every line to the
# console as it arrives, and keeps the same lines in a log file. Returns
# the command's exit code (cmd /c passes it through).
function Invoke-Logged {
    param(
        [string]$Name,
        [string]$FileName,
        [string[]]$CommandArguments,
        [string]$LogPath
    )

    Write-Host ""
    Write-Host "==> $Name"
    $startedAt = (Get-Date).ToUniversalTime().ToString("yyyy-MM-dd HH:mm:ss 'UTC'")
    $stopwatch = [System.Diagnostics.Stopwatch]::StartNew()

    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $env:ComSpec
    $psi.Arguments = '/d /s /c ""' + $FileName + '" ' + ($CommandArguments -join ' ') + ' 2>&1"'
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.WorkingDirectory = $repoRoot
    # yq-bench writes UTF-8; decode the pipe as UTF-8 so the log keeps
    # the command's text as it was written.
    $psi.StandardOutputEncoding = New-Object System.Text.UTF8Encoding($false)

    $proc = New-Object System.Diagnostics.Process
    $proc.StartInfo = $psi
    [void]$proc.Start()

    $lines = New-Object System.Collections.Generic.List[string]
    while ($null -ne ($line = $proc.StandardOutput.ReadLine())) {
        Write-Host $line
        $lines.Add($line)
    }
    $proc.WaitForExit()
    $exitCode = $proc.ExitCode
    $stopwatch.Stop()
    $elapsed = [math]::Round($stopwatch.Elapsed.TotalSeconds, 1)

    $logContent = New-Object System.Collections.Generic.List[string]
    $logContent.Add("# command: $FileName $($CommandArguments -join ' ')")
    $logContent.Add("# started: $startedAt")
    $logContent.Add("# exit code: $exitCode")
    $logContent.Add("# elapsed: $elapsed s")
    $logContent.Add("# (the lines below are the command's merged stdout and stderr)")
    $logContent.AddRange($lines)
    [System.IO.File]::WriteAllLines($LogPath, $logContent, (New-Object System.Text.UTF8Encoding($false)))

    Write-Host ("-- exit code {0}, {1} s, log: {2}" -f $exitCode, $elapsed, $LogPath)
    $proc.Dispose()
    return $exitCode
}

# --- build ----------------------------------------------------------------

$buildExit = Invoke-Logged -Name "cargo build --release -p yq-bench -p yq-app-desktop" `
    -FileName $cargoExe -CommandArguments @("build", "--release", "-p", "yq-bench", "-p", "yq-app-desktop") `
    -LogPath (Join-Path $logsDir "0-build.log")
if ($buildExit -ne 0) {
    Write-Host "FAILED: cargo build --release -p yq-bench -p yq-app-desktop (exit code $buildExit)"
    exit 1
}

if (-not (Test-Path $exe)) {
    Write-Host "FAILED: $exe is missing after a successful build."
    exit 1
}

if ($BuildOnly) {
    Write-Host ""
    Write-Host "Phase 1A bench: build only (-BuildOnly); no measurement was run."
    exit 0
}

# --- the four measurement commands, in the plan's order -------------------
#
# Check marks whether the command carries --check: its exit code 1 then
# means a missed threshold (a result to record), not a run failure.

$commands = @(
    [pscustomobject]@{ Name = "[1/4] first-frame --runs 10 --check"
        Args = @("first-frame", "--runs", "10", "--check", "--out", "docs/bench/reports/phase1a-first-frame.json")
        Log = "1-first-frame.log"
        Report = "docs/bench/reports/phase1a-first-frame.json"
        Check = $true }
    [pscustomobject]@{ Name = "[2/4] stream 1920x1080 scene --check"
        Args = @("stream", "--seconds", "30", "--width", "1920", "--height", "1080", "--source", "scene", "--check", "--out", "docs/bench/reports/phase1a-stream-1080p-scene.json")
        Log = "2-stream-1080p-scene.log"
        Report = "docs/bench/reports/phase1a-stream-1080p-scene.json"
        Check = $true }
    [pscustomobject]@{ Name = "[3/4] stream 1920x1080 desktop"
        Args = @("stream", "--seconds", "30", "--width", "1920", "--height", "1080", "--source", "desktop", "--out", "docs/bench/reports/phase1a-stream-1080p-desktop.json")
        Log = "3-stream-1080p-desktop.log"
        Report = "docs/bench/reports/phase1a-stream-1080p-desktop.json"
        Check = $false }
    [pscustomobject]@{ Name = "[4/4] stream 2560x1600 scene"
        Args = @("stream", "--seconds", "30", "--width", "2560", "--height", "1600", "--source", "scene", "--out", "docs/bench/reports/phase1a-stream-2560x1600-scene.json")
        Log = "4-stream-2560x1600-scene.log"
        Report = "docs/bench/reports/phase1a-stream-2560x1600-scene.json"
        Check = $false }
)

$anyCheckMissed = $false
$anyCommandFailed = $false

foreach ($cmd in $commands) {
    $logPath = Join-Path $logsDir $cmd.Log
    $exitCode = Invoke-Logged -Name $cmd.Name -FileName $exe -CommandArguments $cmd.Args -LogPath $logPath
    if ($exitCode -eq 0) {
        $status = "OK"
    } elseif ($cmd.Check -and $exitCode -eq 1) {
        # yq-bench's contract: exit 1 is only a --check threshold miss.
        $status = "CHECK-MISSED"
        $anyCheckMissed = $true
    } else {
        $status = "FAILED"
        $anyCommandFailed = $true
    }
    Write-Host ("SUMMARY {0}: exit={1} report={2}" -f $status, $exitCode, $cmd.Report)
}

Write-Host ""
if ($anyCommandFailed -or $anyCheckMissed) {
    Write-Host "Phase 1A bench: FAILED (see the summaries and logs above)."
    exit 1
}
Write-Host "Phase 1A bench: all four reports written, every --check passed."
exit 0
