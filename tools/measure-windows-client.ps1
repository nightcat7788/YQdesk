#Requires -Version 7.2
<#
Measure an unpacked, previously verified Windows client in an isolated profile.
The runner can stay hidden under SW_HIDE. Window creation, visibility and
library loading are separate observations. None is time to interaction.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$ReleaseDir,
    [Parameter(Mandatory)][string]$Report
)
$ErrorActionPreference = 'Stop'
$base = (Resolve-Path -LiteralPath $ReleaseDir).Path
$exe = (Get-Item -LiteralPath (Join-Path $base 'yqdesk_flutter.exe')).FullName
$dll = Join-Path $base 'yq_ffi.dll'
$outFile = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Report)
if (Test-Path -LiteralPath $outFile) { throw 'Use a new report path.' }
$reportData = [ordered]@{
    version = (Get-Item -LiteralPath $exe).VersionInfo.FileVersion
    clientSha256 = (Get-FileHash -LiteralPath $exe).Hash
    dllSha256 = (Get-FileHash -LiteralPath $dll).Hash
    scope = 'Windows Flutter process, isolated first-run screen, no session'
    launches = @()
    samples = @()
}
$scratch = Join-Path ([IO.Path]::GetTempPath()) ('yqdesk-qa-' + [guid]::NewGuid())
$userRoot = Join-Path $scratch 'profile'
$serviceRoot = Join-Path $scratch 'service'
$priorTiming = $env:YQDESK_STARTUP_TIMINGS
$priorUser = $env:YQDESK_DATA_DIR
$priorService = $env:YQDESK_PROGRAM_DATA
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class YqClientMeasurement {
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr parent, IntPtr after, string cls, string title);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr GetPropW(IntPtr hwnd, string key);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint msg, UIntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint id);
}
'@
function Get-YqClientSample([Diagnostics.Process]$Client, [double]$Elapsed) {
    $Client.Refresh()
    if ($Client.HasExited -or !$Client.Responding) { throw 'Client exited or stopped responding.' }
    $row = [ordered]@{
        elapsedSec = [math]::Round($Elapsed, 2)
        privateBytes = $Client.PrivateMemorySize64
        workingSetBytes = $Client.WorkingSet64
        threads = $Client.Threads.Count
        handles = $Client.HandleCount
        cpuSec = [math]::Round($Client.TotalProcessorTime.TotalSeconds, 3)
        dedicatedGpuBytes = $null
        sharedGpuBytes = $null
    }
    # Missing performance counters are unknown, not zero.
    try {
        $gpu = @(Get-CimInstance -ClassName Win32_PerfFormattedData_GPUPerformanceCounters_GPUProcessMemory -Filter "Name LIKE 'pid_$($Client.Id)_%'" -OperationTimeoutSec 4 |
            Where-Object { $_.Name.StartsWith("pid_$($Client.Id)_") })
        if ($gpu.Count -gt 0) {
            $row.dedicatedGpuBytes = ($gpu | Measure-Object -Property DedicatedUsage -Sum).Sum
            $row.sharedGpuBytes = ($gpu | Measure-Object -Property SharedUsage -Sum).Sum
        }
    } catch { Write-Verbose 'GPU counters unavailable on this machine.' }
    return $row
}
try {
    [void](New-Item -ItemType Directory -Path $userRoot)
    $env:YQDESK_STARTUP_TIMINGS = '1'
    $env:YQDESK_DATA_DIR = $userRoot
    $env:YQDESK_PROGRAM_DATA = $serviceRoot
    $settings = @{server_url='http://127.0.0.1:1'; registration_code=''; device_alias='Local QA'
        short_id=$null; lan_discovery=$false; allow_remote=$null; network_route_mode='auto'}
    $settings | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $userRoot 'settings.json') -Encoding utf8NoBOM
    foreach ($stage in 'first','repeat') {
        if (Get-Process -Name yqdesk_flutter -ErrorAction SilentlyContinue) { throw 'Existing client detected. Leave it running and defer this check.' }
        $startTicks = [Diagnostics.Stopwatch]::GetTimestamp()
        $clock = [Diagnostics.Stopwatch]::StartNew()
        $handle = [IntPtr]::Zero
        $proc = Start-Process -FilePath $exe -WorkingDirectory $base -WindowStyle Hidden -PassThru
        try {
            $started = $clock.Elapsed.TotalMilliseconds
            Write-Output "Launch returned after $started ms"
            do {
                Start-Sleep -Milliseconds 10
                $proc.Refresh()
                if ($proc.HasExited -or $clock.Elapsed.TotalSeconds -gt 30) { throw 'No first window from the test process.' }
                # Skip unrelated windows with the same title. Only ever adopt
                # the HWND of this launch, under the original 30 s deadline.
                $candidate = [IntPtr]::Zero
                do {
                    $candidate = [YqClientMeasurement]::FindWindowExW([IntPtr]::Zero,$candidate,'FLUTTER_RUNNER_WIN32_WINDOW','YQdesk')
                    if ($candidate -eq [IntPtr]::Zero) { break }
                    [uint32]$pidFound = 0
                    if ([YqClientMeasurement]::GetWindowThreadProcessId($candidate,[ref]$pidFound) -and $pidFound -eq $proc.Id) {
                        $handle = $candidate
                        break
                    }
                } while ($clock.Elapsed.TotalSeconds -le 30)
            } until ($handle -ne [IntPtr]::Zero)
            [uint32]$owner = 0
            if (![YqClientMeasurement]::GetWindowThreadProcessId($handle,[ref]$owner) -or $owner -ne $proc.Id) { throw 'Window does not belong to the test process.' }
            $created = $clock.Elapsed.TotalMilliseconds
            do {
                $proc.Refresh()
                if ($proc.HasExited -or $clock.Elapsed.TotalSeconds -gt 30) { throw 'Release library not loaded.' }
                $loaded = @($proc.Modules | Where-Object { $_.FileName -eq $dll }).Count
                if (!$loaded) { Start-Sleep -Milliseconds 20 }
            } until ($loaded)
            $reportData.launches += [ordered]@{
                stage=$stage; launchReturnedMs=[math]::Round($started,1); createdWindowMs=[math]::Round($created,1)
                observedDllMs=[math]::Round($clock.Elapsed.TotalMilliseconds,1)
                visibleAtDllObservation=[YqClientMeasurement]::IsWindowVisible($handle)
            }
            Write-Output ($reportData.launches[-1] | ConvertTo-Json -Compress)
            # Sample at the original times. Read optional process-local QPC
            # markers afterwards so older clients keep the same protocol.
            if ($stage -eq 'first') { Start-Sleep -Seconds 3 } else {
                $idle = [Diagnostics.Stopwatch]::StartNew()
                for ($step = 0; $step -le 20; ++$step) {
                    $wait = $step * 30000 - $idle.Elapsed.TotalMilliseconds
                    if ($wait -gt 0) { Start-Sleep -Milliseconds ([math]::Ceiling($wait)) }
                    $row = Get-YqClientSample $proc $idle.Elapsed.TotalSeconds
                    $reportData.samples += $row
                    Write-Output ($row | ConvertTo-Json -Compress)
                }
            }
            foreach ($marker in 'FirstFrame','HomeFrame') {
                $stamp = [YqClientMeasurement]::GetPropW($handle, "YQdesk.$($marker)Ticks").ToInt64()
                $reportData.launches[-1]["$($marker)Ms"] = if ($stamp -ge $startTicks -and $stamp -le [Diagnostics.Stopwatch]::GetTimestamp()) {
                    [math]::Round(1000.0 * ($stamp - $startTicks) / [Diagnostics.Stopwatch]::Frequency, 2)
                } else { $null }
            }
        } finally {
            if (!$proc.HasExited) {
                # WM_CLOSE hides the tray application. Use its orderly shutdown
                # handler on this one window only. Never broadcast a message.
                if ($handle -eq [IntPtr]::Zero) { $handle = $proc.MainWindowHandle }
                [uint32]$owner = 0
                if ($handle -ne [IntPtr]::Zero -and [YqClientMeasurement]::GetWindowThreadProcessId($handle, [ref]$owner) -and $owner -eq $proc.Id) {
                    [void][YqClientMeasurement]::PostMessageW($handle, 0x16, [UIntPtr]1, [IntPtr]::Zero)
                }
                if (!$proc.WaitForExit(10000)) {
                    $proc.Kill()
                    $proc.WaitForExit()
                    Write-Warning 'Test process did not exit cleanly.'
                }
            }
            if ($proc.ExitCode -ne 0) { throw "Client returned $($proc.ExitCode)" }
            $proc.Dispose()
        }
    }
    $payload = [Text.Encoding]::UTF8.GetBytes(($reportData | ConvertTo-Json -Depth 5) + "`n")
    $stream = [IO.File]::Open($outFile, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write)
    try { $stream.Write($payload, 0, $payload.Length) } finally { $stream.Dispose() }
} finally {
    $env:YQDESK_STARTUP_TIMINGS = $priorTiming
    $env:YQDESK_DATA_DIR = $priorUser
    $env:YQDESK_PROGRAM_DATA = $priorService
    $item = Get-Item -LiteralPath $scratch -ErrorAction SilentlyContinue
    if ($item -and $item.FullName -eq [IO.Path]::GetFullPath($scratch) -and !$item.LinkType -and $item.Name -match '^yqdesk-qa-[0-9a-f-]{36}$') {
        Remove-Item -LiteralPath $item.FullName -Recurse -Force
    }
}
