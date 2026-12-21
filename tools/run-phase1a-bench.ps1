# run-phase1a-bench.ps1 - the phase 1A measurement suite (Task 18).
#
# Builds the release binaries, then runs the five yq-bench commands from
# the plan, in the plan's order. yq-bench itself waits for a quiet window
# before each measurement (capped at 45 minutes); this script does not
# wait again and adds nothing to that wait.
#
# Preconditions - a number counts only on a machine in this state:
#   - an unlocked desktop: the bench cannot light the display of a locked
#     one (the preflight refuses while LogonUI is running);
#   - the display lit, or lit and held on by the bench for the run. A run
#     whose display the bench could not keep on (display: NOT held), in
#     which the compositor composed more often than the display refreshes
#     (compositor: UNPACED: a dark display, or the same-machine loop
#     feeding itself), or whose controller window the bench could not
#     cloak (controller window: NOT cloaked: that window's own frames can
#     feed the capture), fails --check whatever its numbers say;
#   - a quiet machine: close the other projects' heavy processes first.
#     The bench's quiet window only looks for cargo, rustc and its own
#     processes by name and sees no other load, so the script records the
#     machine's load before every command (docs\bench\reports\*.load.txt);
#   - nobody at mouse or keyboard while a command runs.
#
# Every command's output goes to the console and to a log file under
# docs\bench\reports\logs\. The script stops at the first non-zero exit
# and ends with that exit code: since the display, compositor and cloak
# checks, yq-bench's exit 1 is an invalid run as often as a missed
# threshold, and there is no point measuring on. It echoes the command's
# last lines (the --check misses, or the error line) and prints one summary
# line per command that ran: its exit code and the display:, compositor: and
# controller window notes of its report.
#
# Preflight, before the build (not under -BuildOnly, which measures
# nothing): the script refuses to start while LogonUI is running, while a
# yq-bench, yq-app-desktop, cargo or rustc process is already running, or
# when the reports of a previous complete run are in docs\bench\reports\
# (this run would overwrite them; -Force lifts that one reason), one line
# per reason.
#
# Exit code:
#   0 - the preflight passed, the build succeeded, every command exited 0
#   1 - the preflight refused, the build failed, or a command exited 1
#       (a --check miss: a threshold, the display not held on, an
#       unpaced compositor, or a controller window not cloaked)
#   any other code - the code the command exited with (yq-bench exits 2
#       when a run fails)
#
# -BuildOnly stops after the release build (exit 0 when it succeeded): it
# exercises the script's plumbing - cargo lookup, build, logging - without
# running a single measurement, and skips the preflight and the load
# records.
#
# Example (repo root):
#   powershell -NoProfile -ExecutionPolicy Bypass -File tools\run-phase1a-bench.ps1
#   powershell -NoProfile -ExecutionPolicy Bypass -File tools\run-phase1a-bench.ps1 -BuildOnly
#   powershell -NoProfile -ExecutionPolicy Bypass -File tools\run-phase1a-bench.ps1 -Force
#
# ASCII only, no BOM (PowerShell 5.1 reads it under the system code page).

param([switch]$BuildOnly, [switch]$Force)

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

$reportsDir = Join-Path $repoRoot "docs/bench/reports"
$logsDir = Join-Path $reportsDir "logs"
$exe = Join-Path $targetDir "release\yq-bench.exe"

# --- the five measurement commands, in the plan's order -------------------
#
# Check marks whether the command carries --check: yq-bench exits 1 then
# for a missed threshold and, since its display, compositor and cloak
# checks, for
# an invalid run as well. Commands 3 and 4 only record and carry no
# --check. Either way a non-zero exit ends the script with that code.
#
# The fifth command (click --check) REALLY moves the mouse cursor and
# clicks one hundred times on the desktop: the preconditions above (an
# unlocked desktop, nobody at mouse or keyboard) are not optional for it -
# a click landing on the wrong window is a stray input on a live machine.

$commands = @(
    [pscustomobject]@{ Name = "[1/5] first-frame --runs 10 --check"
        Args = @("first-frame", "--runs", "10", "--check", "--out", "docs/bench/reports/phase1a-first-frame.json")
        Log = "1-first-frame.log"
        Report = "docs/bench/reports/phase1a-first-frame.json"
        Check = $true }
    [pscustomobject]@{ Name = "[2/5] stream 1920x1080 scene --check"
        Args = @("stream", "--seconds", "30", "--width", "1920", "--height", "1080", "--source", "scene", "--check", "--out", "docs/bench/reports/phase1a-stream-1080p-scene.json")
        Log = "2-stream-1080p-scene.log"
        Report = "docs/bench/reports/phase1a-stream-1080p-scene.json"
        Check = $true }
    [pscustomobject]@{ Name = "[3/5] stream 1920x1080 desktop"
        Args = @("stream", "--seconds", "30", "--width", "1920", "--height", "1080", "--source", "desktop", "--out", "docs/bench/reports/phase1a-stream-1080p-desktop.json")
        Log = "3-stream-1080p-desktop.log"
        Report = "docs/bench/reports/phase1a-stream-1080p-desktop.json"
        Check = $false }
    [pscustomobject]@{ Name = "[4/5] stream 2560x1600 scene"
        Args = @("stream", "--seconds", "30", "--width", "2560", "--height", "1600", "--source", "scene", "--out", "docs/bench/reports/phase1a-stream-2560x1600-scene.json")
        Log = "4-stream-2560x1600-scene.log"
        Report = "docs/bench/reports/phase1a-stream-2560x1600-scene.json"
        Check = $false }
    # Moves the mouse cursor and really clicks 100 times: unlocked desktop,
    # user away - the preconditions above are not optional for this one.
    [pscustomobject]@{ Name = "[5/5] click --check"
        Args = @("click", "--clicks", "100", "--check", "--out", "docs/bench/reports/phase1b-click.json")
        Log = "5-click.log"
        Report = "docs/bench/reports/phase1b-click.json"
        Check = $true }
)

# --- preflight --------------------------------------------------------------
#
# Three states make every number of a run worthless, so the script refuses
# to start in them, before anything is built: one line per reason, exit 1.
# -Force lifts only the last of them. -BuildOnly skips the preflight: it
# measures nothing, writes no report and starts no bench, so none of the
# three applies to it.

if (-not $BuildOnly) {
    $reasons = New-Object System.Collections.Generic.List[string]

    # A locked desktop: the bench's calls cannot light its display.
    $lockScreen = @(Get-Process -Name LogonUI -ErrorAction SilentlyContinue)
    if ($lockScreen.Count -gt 0) {
        $reasons.Add("the workstation is locked (LogonUI is running): the bench cannot light the display of a locked desktop; unlock it first.")
    }

    # yq-bench would wait in vain for its quiet window (up to 45 minutes
    # per command), and another bench or app instance would share the
    # machine with it.
    $running = @(Get-Process -Name yq-bench, yq-app-desktop, cargo, rustc -ErrorAction SilentlyContinue)
    if ($running.Count -gt 0) {
        $listed = ($running | ForEach-Object { "{0} (pid {1})" -f $_.ProcessName, $_.Id }) -join ", "
        $reasons.Add("processes that keep yq-bench from its quiet window are already running: $listed; close them first.")
    }

    # The four reports of a previous complete run. A partial set, left by
    # a run that stopped on a non-zero exit, may be measured over.
    $previous = @($commands | Where-Object { Test-Path $_.Report })
    if (-not $Force -and $previous.Count -eq $commands.Count) {
        $listed = ($previous | ForEach-Object { $_.Report }) -join ", "
        $reasons.Add("the reports of a previous complete run are in docs\bench\reports and this run would overwrite them: $listed; move them away, or pass -Force.")
    }

    if ($reasons.Count -gt 0) {
        Write-Host ""
        foreach ($reason in $reasons) {
            Write-Host "PREFLIGHT: refused - $reason"
        }
        Write-Host "Phase 1A bench: refused to start; nothing was built or run."
        exit 1
    }
}

# The directories are created after the preflight: a refused run leaves
# nothing behind.
New-Item -ItemType Directory -Force -Path $reportsDir | Out-Null
New-Item -ItemType Directory -Force -Path $logsDir | Out-Null

# The two Win32 calls the load record needs and no cmdlet offers, compiled
# once and before the build (a compile error must not cost a build): how
# long ago the user last touched mouse or keyboard (GetLastInputInfo), and
# the whole machine's idle and total processor time (GetSystemTimes, what
# the "% Processor Time" counter is computed from; Get-Counter only knows
# the counter's name in the UI language, so it fails on a non-English
# Windows).
if (-not $BuildOnly -and -not ("YqPhase1aBench.Native" -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
// An alias, not "using ...ComTypes": under Windows PowerShell 5.1 a bare
// FILETIME is ambiguous between System.Runtime.InteropServices and
// System.Runtime.InteropServices.ComTypes.
using FILETIME = System.Runtime.InteropServices.ComTypes.FILETIME;

namespace YqPhase1aBench {
    public static class Native {
        [StructLayout(LayoutKind.Sequential)]
        private struct LASTINPUTINFO {
            public uint cbSize;
            public uint dwTime;
        }

        [DllImport("user32.dll")]
        private static extern bool GetLastInputInfo(ref LASTINPUTINFO plii);

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool GetSystemTimes(out FILETIME idle, out FILETIME kernel, out FILETIME user);

        // Milliseconds since the user's last mouse or keyboard input, or
        // -1 when the call fails. Both tick counts count from the boot,
        // and the unsigned subtraction survives their wrap after 49.7
        // days.
        public static int UserIdleMilliseconds() {
            LASTINPUTINFO info = new LASTINPUTINFO();
            info.cbSize = (uint)Marshal.SizeOf(typeof(LASTINPUTINFO));
            if (!GetLastInputInfo(ref info)) {
                return -1;
            }
            return (int)unchecked((uint)Environment.TickCount - info.dwTime);
        }

        // The whole machine's processor time since the boot, in
        // milliseconds: the idle time, and all the time there was (kernel
        // time counts the idle time in, so kernel + user is every logical
        // processor's time).
        public static void GetProcessorTimes(out double idleMs, out double totalMs) {
            FILETIME idle, kernel, user;
            if (!GetSystemTimes(out idle, out kernel, out user)) {
                throw new Exception("GetSystemTimes failed, Win32 error " + Marshal.GetLastWin32Error());
            }
            idleMs = ToMilliseconds(idle);
            totalMs = ToMilliseconds(kernel) + ToMilliseconds(user);
        }

        private static double ToMilliseconds(FILETIME filetime) {
            long hundreds = ((long)filetime.dwHighDateTime << 32) | (uint)filetime.dwLowDateTime;
            return hundreds / 10000.0;
        }
    }
}
'@
}

# Runs one command through cmd so its stderr is merged into the piped
# stdout (one reader, no deadlock, and under $ErrorActionPreference = "Stop"
# no stderr line of a native command can become a terminating error when
# this script's own stderr is redirected), streams every line to the
# console as it arrives, and keeps the same lines in a log file. Returns
# the command's exit code (cmd /c passes it through). On a non-zero exit
# the command's last lines are echoed once more: yq-bench prints the
# --check misses, or its one error line, after everything else.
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

    if ($exitCode -ne 0) {
        # The lines that say why are the command's last ones, and the
        # script ends with this exit code (see the measurement run): they
        # are echoed once more so they do not stay buried above the child
        # roles' log lines.
        $tailCount = [math]::Min(16, $lines.Count)
        Write-Host ("-- last {0} line(s) of the command's output:" -f $tailCount)
        foreach ($tailLine in ($lines | Select-Object -Last $tailCount)) {
            Write-Host "  | $tailLine"
        }
    }

    $proc.Dispose()
    return $exitCode
}

# One snapshot of the processor time every process has used since it
# started: a hashtable pid to milliseconds, the same as a list (pid, name,
# milliseconds), and the count of the processes whose time could not be
# read (the protected system processes; their time is still in the
# machine's total).
function Get-ProcessCpuTimes {
    $times = @{}
    $processes = New-Object System.Collections.Generic.List[object]
    $unreadable = 0
    foreach ($process in @(Get-Process)) {
        try {
            $cpuMs = $process.TotalProcessorTime.TotalMilliseconds
            $name = $process.ProcessName
        } catch {
            $unreadable++
            continue
        }
        $times[$process.Id] = $cpuMs
        $processes.Add([pscustomobject]@{ Id = $process.Id; Name = $name; CpuMs = $cpuMs })
    }
    return [pscustomobject]@{ Times = $times; Processes = $processes; Unreadable = $unreadable }
}

# Writes the load record of one command: samples the machine for $Seconds
# just before the command starts and writes what it saw beside the
# command's report (its name, .load.txt). The bench's quiet window only
# knows cargo, rustc and its own processes by name, so this record is what
# tells a quiet machine from a busy one: the machine's % Processor Time
# over the window, how long the user had been idle at the window's start
# and at its end, and the $Top processes by processor time spent in the
# window, in percent of all logical processors. Read-only: two process
# snapshots and one sleep, nothing is changed. The sample is taken before
# yq-bench starts, and yq-bench then waits for its own quiet window (60
# seconds at least) before it measures.
function Write-LoadRecord {
    param(
        [string]$Name,
        [string]$OutPath,
        [int]$Seconds = 3,
        [int]$Top = 8
    )

    $invariant = [System.Globalization.CultureInfo]::InvariantCulture
    $logical = [Environment]::ProcessorCount
    $sampledAt = (Get-Date).ToUniversalTime().ToString("yyyy-MM-dd HH:mm:ss 'UTC'")
    $clock = [System.Diagnostics.Stopwatch]::StartNew()

    # The processes' window wraps the machine's, which wraps the two idle
    # readings; each is divided by its own length.
    $before = Get-ProcessCpuTimes
    $processStartedMs = $clock.Elapsed.TotalMilliseconds
    $systemIdleBefore = 0.0
    $systemTotalBefore = 0.0
    [YqPhase1aBench.Native]::GetProcessorTimes([ref]$systemIdleBefore, [ref]$systemTotalBefore)
    $systemStartedMs = $clock.Elapsed.TotalMilliseconds
    $idleStartedMs = [YqPhase1aBench.Native]::UserIdleMilliseconds()
    $idleStartedAtMs = $clock.Elapsed.TotalMilliseconds

    Start-Sleep -Seconds $Seconds

    $idleEndedMs = [YqPhase1aBench.Native]::UserIdleMilliseconds()
    $idleEndedAtMs = $clock.Elapsed.TotalMilliseconds
    $systemIdleAfter = 0.0
    $systemTotalAfter = 0.0
    [YqPhase1aBench.Native]::GetProcessorTimes([ref]$systemIdleAfter, [ref]$systemTotalAfter)
    $systemEndedMs = $clock.Elapsed.TotalMilliseconds
    $after = Get-ProcessCpuTimes
    $processEndedMs = $clock.Elapsed.TotalMilliseconds
    $clock.Stop()

    # The machine: the share of all logical processors' time that was not
    # idle is their % Processor Time.
    $processWindowMs = $processEndedMs - $processStartedMs
    $systemWindowMs = $systemEndedMs - $systemStartedMs
    $systemTotalMs = $systemTotalAfter - $systemTotalBefore
    $busyText = "n/a (GetSystemTimes did not advance)"
    if ($systemTotalMs -gt 0) {
        $busyPercent = 100.0 * (1.0 - ($systemIdleAfter - $systemIdleBefore) / $systemTotalMs)
        $busyPercent = [math]::Max(0.0, [math]::Min(100.0, $busyPercent))
        $busyText = $busyPercent.ToString("F1", $invariant)
    }

    # Every process that was there at both ends of the window, by the
    # processor time it spent in the window.
    $spent = New-Object System.Collections.Generic.List[object]
    foreach ($process in $after.Processes) {
        if (-not $before.Times.ContainsKey($process.Id)) {
            continue
        }
        $spentMs = $process.CpuMs - $before.Times[$process.Id]
        if ($spentMs -le 0 -or $processWindowMs -le 0) {
            # Nothing spent, or a pid reused inside the window.
            continue
        }
        $percent = 100.0 * $spentMs / ($processWindowMs * $logical)
        $spent.Add([pscustomobject]@{
            Name = $process.Name
            Id = $process.Id
            Percent = $percent
            Cores = $percent * $logical / 100.0
        })
    }
    # Not $top: PowerShell variable names are case-insensitive, and $top is
    # the [int]$Top parameter - assigning a list to it fails.
    $topRows = @($spent | Sort-Object -Property Percent -Descending | Select-Object -First $Top)

    # Without input the idle time grows by exactly the time between the
    # two readings; input inside the window resets it.
    $idleText = "unknown (GetLastInputInfo failed)"
    $inputDuringSample = $false
    if ($idleStartedMs -ge 0 -and $idleEndedMs -ge 0) {
        $idleStartText = ($idleStartedMs / 1000.0).ToString("F1", $invariant)
        $idleEndText = ($idleEndedMs / 1000.0).ToString("F1", $invariant)
        $idleText = "$idleStartText s at the start of the window, $idleEndText s at its end"
        $inputDuringSample = ($idleEndedMs - $idleStartedMs) -lt (($idleEndedAtMs - $idleStartedAtMs) - 100.0)
    }

    # In seconds: the stopwatch readings above are milliseconds.
    $processWindow = ($processWindowMs / 1000.0).ToString("F2", $invariant)
    $systemWindow = ($systemWindowMs / 1000.0).ToString("F2", $invariant)
    $unreadable = [math]::Max($before.Unreadable, $after.Unreadable)

    $lines = New-Object System.Collections.Generic.List[string]
    $lines.Add(('# machine load before the command "{0}"' -f $Name))
    $lines.Add("# sampled: $sampledAt; window $Seconds s (processes $processWindow s, machine $systemWindow s; the two process snapshots take a moment each); $logical logical processors")
    $lines.Add("# % Processor Time, the whole machine (GetSystemTimes; 100 = every logical processor busy): $busyText")
    $lines.Add("# user idle, mouse and keyboard (GetLastInputInfo): $idleText")
    if ($inputDuringSample) {
        $lines.Add("# INPUT DURING THE SAMPLE: mouse or keyboard was touched inside the window")
    }
    $lines.Add("# top $Top processes by processor time spent in the window. percent: the share of all $logical logical processors the process used (100 = it alone kept every one of them busy). cores: the same in logical processors (100 percent = $logical cores)")
    $lines.Add("# not in the list: the $unreadable processes whose time could not be read (protected system processes), the processes that began and ended inside the window, and every process outside the top $Top")
    $lines.Add("# their time is in the machine's % Processor Time. The sample was taken before yq-bench started; yq-bench then waits for its own quiet window (60 seconds at least) before it measures")
    $lines.Add(("{0,5}  {1,-32} {2,7} {3,9} {4,8}" -f "rank", "process name", "pid", "percent", "cores"))
    $rank = 0
    foreach ($row in $topRows) {
        $rank++
        $lines.Add(("{0,5}  {1,-32} {2,7} {3,9} {4,8}" -f $rank, $row.Name, $row.Id, $row.Percent.ToString("F2", $invariant), $row.Cores.ToString("F2", $invariant)))
    }
    if ($rank -eq 0) {
        $lines.Add("(no process spent processor time in the window)")
    }
    [System.IO.File]::WriteAllLines($OutPath, $lines, (New-Object System.Text.UTF8Encoding($false)))

    # The console gets the gist of it; the file has the list.
    $topText = "(none)"
    if ($topRows.Count -gt 0) {
        $topText = (($topRows | Select-Object -First 3 | ForEach-Object { "{0} {1} %" -f $_.Name, $_.Percent.ToString("F2", $invariant) }) -join ", ")
    }
    Write-Host ("-- load record: % Processor Time {0} (100 = every logical processor busy); user idle {1}" -f $busyText, $idleText)
    if ($inputDuringSample) {
        Write-Host "-- load record: INPUT DURING THE SAMPLE (mouse or keyboard was touched inside the window)"
    }
    Write-Host ("-- load record: top processes: {0}" -f $topText)
    Write-Host ("-- load record written: {0}" -f $OutPath)
}

# One kind of note out of a JSON report: every string of its notes array
# that begins with $Prefix, joined with " | ". The display:,
# compositor: and controller window notes are the report's own word on
# whether the run was valid (the display held on by the bench; the
# compositor's count against the display's refresh rate; the controller's
# window excluded from the capture and cloaked), and --check fails a run
# on their failure forms, so they belong next to the exit code in the
# summary.
function Get-ReportNote {
    param(
        [string]$ReportPath,
        [string]$Prefix
    )

    $found = New-Object System.Collections.Generic.List[string]
    $text = [System.IO.File]::ReadAllText($ReportPath, [System.Text.Encoding]::UTF8)
    $report = ConvertFrom-Json -InputObject $text
    foreach ($note in @($report.notes)) {
        if ($note -is [string] -and $note.StartsWith($Prefix, [System.StringComparison]::Ordinal)) {
            $found.Add($note)
        }
    }
    if ($found.Count -eq 0) {
        return "(the report has no $Prefix note)"
    }
    return ($found -join " | ")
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

# --- the measurement run ---------------------------------------------------
#
# A load record, the command, then its summary entry. The first non-zero
# exit stops the run with that exit code: whether the command missed a
# threshold, ran invalid (display, compositor, cloak) or failed, the next
# command would only measure the same machine state again.

$results = New-Object System.Collections.Generic.List[object]
$stoppedName = ""
$stoppedExit = 0

foreach ($cmd in $commands) {
    # The load record is named after the report it sits beside.
    $loadPath = Join-Path $reportsDir ([System.IO.Path]::GetFileNameWithoutExtension($cmd.Report) + ".load.txt")
    # .NET resolves a relative path against the process's directory, not
    # against this script's location: the report is read by its full path.
    $reportPath = Join-Path $repoRoot $cmd.Report

    Write-Host ""
    Write-LoadRecord -Name $cmd.Name -OutPath $loadPath -Seconds 3

    $startedUtc = [DateTime]::UtcNow
    $logPath = Join-Path $logsDir $cmd.Log
    $exitCode = Invoke-Logged -Name $cmd.Name -FileName $exe -CommandArguments $cmd.Args -LogPath $logPath

    # Only a report this run wrote is read: a command that fails before it
    # writes one leaves an older file of the same name in place.
    $reportItem = if (Test-Path $reportPath) { Get-Item $reportPath } else { $null }
    if ($null -ne $reportItem -and $reportItem.LastWriteTimeUtc -ge $startedUtc) {
        $displayNote = Get-ReportNote -ReportPath $reportPath -Prefix "display:"
        $compositorNote = Get-ReportNote -ReportPath $reportPath -Prefix "compositor:"
        $windowNote = Get-ReportNote -ReportPath $reportPath -Prefix "controller window"
    } else {
        $displayNote = "(this run wrote no report)"
        $compositorNote = "(this run wrote no report)"
        $windowNote = "(this run wrote no report)"
    }

    $meaning = ""
    if ($exitCode -eq 1 -and $cmd.Check) {
        $meaning = " (--check miss: a threshold, the display not held on, an unpaced compositor, or a controller window not cloaked)"
    } elseif ($exitCode -ne 0) {
        $meaning = " (failed)"
    }
    $results.Add([pscustomobject]@{
        Name = $cmd.Name
        ExitCode = $exitCode
        Meaning = $meaning
        Report = $cmd.Report
        Display = $displayNote
        Compositor = $compositorNote
        Window = $windowNote
    })

    if ($exitCode -ne 0) {
        $stoppedName = $cmd.Name
        $stoppedExit = $exitCode
        break
    }
}

Write-Host ""
Write-Host "Phase 1A bench: summary (exit code, then the report's display:, compositor: and controller window notes)"
foreach ($result in $results) {
    Write-Host ("SUMMARY {0}: exit={1}{2} | {3} | {4} | {5} | report={6}" -f $result.Name, $result.ExitCode, $result.Meaning, $result.Display, $result.Compositor, $result.Window, $result.Report)
}

if ($stoppedExit -ne 0) {
    Write-Host ("Phase 1A bench: FAILED - stopped at {0} with its exit code {1}; see the summary and the logs above." -f $stoppedName, $stoppedExit)
    exit $stoppedExit
}
Write-Host "Phase 1A bench: all five reports written, every --check passed."
exit 0
