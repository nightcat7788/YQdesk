#Requires -Version 7.0
# Real UDP between the two exchange implementations. No GNB adapters, status
# files or external peers. The production entry points still reject loopback.
[CmdletBinding()]
param([string]$Python = $(if ($IsWindows) { 'python.exe' } else { 'python3' }))

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '../test-gnb-pair.ps1') -LocalAddress 127.0.0.1 -PeerAddress 127.0.0.1
. (Join-Path $PSScriptRoot '../compare-gnb-pair.ps1')
$macTool = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../test-gnb-pair-macos.py')).Path

# Both ports stay bound from selection to completion. The first stdout line
# announces the Python port, then stdin releases it after PowerShell connects.
$peerCode = @'
import json, runpy, socket, sys, time

tool = runpy.run_path(sys.argv[1])
with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
    sock.bind(("127.0.0.1", 0))
    sock.connect(("127.0.0.1", int(sys.argv[2])))
    print(sock.getsockname()[1], flush=True)
    if sys.stdin.readline() != "go\n":
        raise SystemExit("missing start signal")
    started = time.time_ns() // 1_000_000
    identity = tool["exchange"](sock, 8)
    finished = time.time_ns() // 1_000_000
    print(json.dumps(tool["make_report"](identity, started, finished)))
'@

function Invoke-YqInteropFixture {
    $local = [Net.Sockets.Socket]::new('InterNetwork', 'Dgram', 'Udp')
    $peer = $null
    try {
        $local.Bind([Net.IPEndPoint]::new([Net.IPAddress]::Loopback, 0))
        $start = [Diagnostics.ProcessStartInfo]::new($Python)
        $start.UseShellExecute = $false
        $start.CreateNoWindow = $true
        $start.RedirectStandardInput = $true
        $start.RedirectStandardOutput = $true
        foreach ($arg in @('-I', '-B', '-c', $peerCode, $macTool, [string]$local.LocalEndPoint.Port)) {
            $start.ArgumentList.Add($arg)
        }
        $peer = [Diagnostics.Process]::Start($start)
        $ready = $peer.StandardOutput.ReadLineAsync()
        if (!$ready.Wait(10000) -or $ready.Result -cnotmatch '^[1-9][0-9]{0,4}$') {
            throw 'Python failed to announce its loopback port.'
        }
        $local.Connect([Net.IPAddress]::Loopback, [int]$ready.Result)
        $response = $peer.StandardOutput.ReadToEndAsync()
        $peer.StandardInput.WriteLine('go')
        $peer.StandardInput.Close()
        $started = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
        $id = Invoke-YqPairExchange $local 8000
        $finished = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
        if (!$peer.WaitForExit(10000) -or $peer.ExitCode -ne 0) { throw 'Python UDP exchange failed.' }

        # Synthetic Windows envelope only. Never claim real service evidence.
        $windows = @{
            schema = 'yqdesk.gnb-pair.v2'
            localRunId = $id.localRunId; peerRunId = $id.peerRunId; pairId = $id.pairId
            startedUnixMs = $started; finishedUnixMs = $finished
            overlayVerified = $true; underlayDirectVerified = $false; failure = $null
            servicePeer = 'unknown'; serviceSampleUnixMs = $null
        }
        $mac = $response.Result | ConvertFrom-Json
        if ($mac.localRunId -cne $id.peerRunId -or $mac.peerRunId -cne $id.localRunId -or
            $mac.pairId -cne $id.pairId -or $id.localRunId -ceq $id.peerRunId) {
            throw 'Run identifiers are not reciprocal or the pair identifiers differ.'
        }
        if ($mac.servicePeer -cne 'unknown' -or $null -ne $mac.serviceSampleUnixMs) {
            throw 'Python claimed service evidence for a loopback exchange.'
        }
        return @{ Windows = $windows; MacJson = $response.Result }
    } finally {
        $local.Dispose()
        if ($peer) {
            if (!$peer.HasExited) { $peer.Kill(); $peer.WaitForExit() }
            $peer.Dispose()
        }
    }
}

$runA = Invoke-YqInteropFixture
$runB = Invoke-YqInteropFixture
if ($runA.Windows.pairId -ceq $runB.Windows.pairId) { throw 'Repeated pair identifier.' }

# Compare the original Python JSON, preserving types and any extra fields.
# The two runs must match internally but never be interchangeable.
$left = [IO.Path]::GetTempFileName()
$right = [IO.Path]::GetTempFileName()
try {
    foreach ($run in @($runA, $runB)) {
        [IO.File]::WriteAllText($left, ($run.Windows | ConvertTo-Json -Compress))
        [IO.File]::WriteAllText($right, $run.MacJson)
        $match = Compare-YqPairReports $left $right $false
        if (!$match.overlayPairVerified -or $match.pairId -cne $run.Windows.pairId -or
            $match.crossNetworkOverlayAccepted -or $match.underlayDirectVerified -or
            $match.bothServicesReportDirect -or $match.separateNetworksConfirmedByOperator -or
            $null -ne $match.failure) {
            throw "Unexpected offline comparison ($($match.failure))."
        }
    }
    [IO.File]::WriteAllText($right, $runA.MacJson)
    $mixed = Compare-YqPairReports $left $right $false
    if ($mixed.overlayPairVerified -or $mixed.failure -cne 'different-exchanges') {
        throw 'Offline comparison failed to reject mixed exchanges.'
    }
} finally {
    Remove-Item -LiteralPath $left, $right -Force
}
Write-Host 'GNB PowerShell/Python interop passed (two loopback UDP exchanges and offline comparison only).'
