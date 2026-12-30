#Requires -Version 7.0
# No system adapter, service file, external peer, admin rights or Pester needed.
$ErrorActionPreference = 'Stop'
$tool = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../test-gnb-pair.ps1')).Path
$compare = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../compare-gnb-pair.ps1')).Path
. $compare
. $tool -LocalAddress 10.199.0.1 -PeerAddress 10.199.0.2

function Assert-YqFixture([bool]$Condition, [string]$Case) {
    if (!$Condition) { throw "Failed: $Case" }
}

foreach ($address in @('127.0.0.1','10.1','::1','localhost','203.0.113.8','224.0.0.1','172.32.0.1')) {
    Assert-YqFixture (!(Test-YqPairAddress $address)) "reject $address"
}
foreach ($address in @('10.199.0.1','192.168.0.3','172.31.2.1')) {
    Assert-YqFixture (Test-YqPairAddress $address) "accept $address"
}
Assert-YqFixture (!(Test-YqPairDestination '10.199.0.127' '10.199.0.0/25')) 'subnet broadcast'
Assert-YqFixture (!(Test-YqPairDestination '10.199.0.128' '10.199.0.128/25')) 'subnet base'
Assert-YqFixture (!(Test-YqPairDestination '10.199.0.1' '10.199.1.0/24')) 'different network'
Assert-YqFixture (Test-YqPairDestination '10.199.0.255' '10.199.0.0/23') 'unicast in a larger network'
Assert-YqFixture (Test-YqPairDestination '10.199.0.2' '10.199.0.2/32') 'host route'

# Substitute the Windows route and adapter lookups with local objects.
$ip = [pscustomobject]@{ IPAddress = $LocalAddress; InterfaceIndex = 21; AddressState = 'Preferred'; InterfaceAlias = 'P2PNet' }
$adapter = [pscustomobject]@{ Status = 'Up'; DriverFileName = 'wintun.sys' }
$route = [pscustomobject]@{ InterfaceIndex = 21; DestinationPrefix = '10.199.0.0/24'; NextHop = '0.0.0.0' }
$addressesFixture = @($ip)
function Get-NetIPAddress { $addressesFixture }
function Get-NetAdapter { $adapter }
function Find-NetRoute { $ip; $route }
function Test-YqFixtureRoute {
    try { return Get-YqPairInterface $LocalAddress $PeerAddress $InterfaceAlias }
    catch { return $_.Exception.Message }
}
Assert-YqFixture ((Test-YqFixtureRoute) -eq 21) 'valid selected route'
$adapter.DriverFileName = 'C:\Windows\System32\drivers\wintun.sys'
Assert-YqFixture ((Test-YqFixtureRoute) -eq 21) 'driver file with complete path'
$adapter.DriverFileName = 'ethernet.sys'
Assert-YqFixture ((Test-YqFixtureRoute) -eq 'adapter-mismatch') 'physical LAN with same alias'
$adapter.DriverFileName = 'wintun.sys'
$route.InterfaceIndex = 7
Assert-YqFixture ((Test-YqFixtureRoute) -eq 'route-mismatch') 'LAN route conflict'
$route.InterfaceIndex = 21
$route.DestinationPrefix = '0.0.0.0/0'
Assert-YqFixture ((Test-YqFixtureRoute) -eq 'route-mismatch') 'default route'
$route.DestinationPrefix = '10.199.0.0/24'
$addressesFixture += [pscustomobject]@{ IPAddress = $PeerAddress }
Assert-YqFixture ((Test-YqFixtureRoute) -eq 'peer-is-local') 'peer address also on this host'

$peer = [pscustomobject]@{ virtualIp = $PeerAddress; direct = $true; nodeId = 12 }
$status = [pscustomobject]@{
    configurationId = 42; running = $true; statusKind = 'ok'; virtualIp = $LocalAddress; updatedUnixMs = 21000L
    binaryFound = $true; wintunFound = $true; pid = 78; localNodeId = 11
    peers = @($peer, [pscustomobject]@{ virtualIp = '10.199.0.9'; direct = $true })
}
function Get-YqFixtureEvidence { Get-YqPairReport $status $LocalAddress $PeerAddress 20000 25000 }
Assert-YqFixture ((Get-YqFixtureEvidence) -eq 'reported-direct') 'matched peer'
$status.wintunFound = $false
Assert-YqFixture ((Get-YqFixtureEvidence) -eq 'unknown') 'missing Wintun'
$status.wintunFound = $true
$status.pid = 0
Assert-YqFixture ((Get-YqFixtureEvidence) -eq 'unknown') 'no GNB process'
$status.pid = 78
$peer.nodeId = 11
Assert-YqFixture ((Get-YqFixtureEvidence) -eq 'unknown') 'peer reporting local node'
$peer.nodeId = 12
$status.configurationId = 0
Assert-YqFixture ((Get-YqFixtureEvidence) -eq 'unknown') 'legacy status'
$status.configurationId = '18446744073709551616'
Assert-YqFixture ((Get-YqFixtureEvidence) -eq 'unknown') 'out-of-range configuration'
$status.configurationId = 42
$peer.direct = $false
Assert-YqFixture ((Get-YqFixtureEvidence) -eq 'not-reported-direct') 'ignore other direct peers'
$peer.direct = 'false'
Assert-YqFixture ((Get-YqFixtureEvidence) -eq 'unknown') 'malformed flag'
$peer.direct = $true
Assert-YqFixture ((Get-YqPairReport $status $LocalAddress $PeerAddress 19000 26000) -eq 'reported-direct') '5-second boundary'
Assert-YqFixture ((Get-YqPairReport $status $LocalAddress $PeerAddress 19000 26001) -eq 'unknown') 'stale by one millisecond'
foreach ($time in @(19000, 19500, 25001)) {
    $status.updatedUnixMs = $time
    Assert-YqFixture ((Get-YqFixtureEvidence) -eq 'unknown') 'reject stale or future snapshot'
}
$status.updatedUnixMs = 21000L
$status.peers += $peer
Assert-YqFixture ((Get-YqFixtureEvidence) -eq 'unknown') 'duplicate peer'

if ($IsWindows) {
    & {
        # Exercise the JSON result without touching any real service status.
        $addressesFixture = @($ip)
        $chosen = [pscustomobject]@{ index = 21 }
        function Get-YqPairInterface { $chosen.index }
        function New-YqPairSocket { [IO.MemoryStream]::new() }
        function Invoke-YqPairExchange {
            Start-Sleep -Milliseconds 5
            New-YqPairIdentity ('a' * 32) ('b' * 32)
        }
        function Get-Content {
            @{
                configurationId = 42; running = $true; virtualIp = $LocalAddress; statusKind = 'ok'
                binaryFound = $true; wintunFound = $true; pid = 78; localNodeId = 11
                peers = @($peer); updatedUnixMs = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
                statusMessage = 'never-print-this'
            } | ConvertTo-Json -Depth 4
        }
        $result = Invoke-YqPairCheck
        Assert-YqFixture ($result.overlayVerified -and $result.servicePeer -eq 'reported-direct' -and
            !$result.underlayDirectVerified) 'separate overlay and underlay claims'
        Assert-YqFixture ($result.serviceSampleUnixMs -ge $result.startedUnixMs -and
            $result.serviceSampleUnixMs -le $result.finishedUnixMs) 'service sample within run'
        Assert-YqFixture (($result | ConvertTo-Json) -notmatch '10\.199|never-print-this') 'no leaked fields'
        function Invoke-YqPairExchange { $chosen.index = 8; 'ABC123ABC123ABC1' }
        $result = Invoke-YqPairCheck
        Assert-YqFixture (!$result.overlayVerified -and !$result.pairId -and
            $result.failure -eq 'route-mismatch') 'route changed during exchange'
    }
}

# Two ephemeral sockets bound only to 127.0.0.1. Production rejects these
# addresses. Exercise the exchange directly without bypassing production gates.
$left = [Net.Sockets.Socket]::new('InterNetwork', 'Dgram', 'Udp')
$right = [Net.Sockets.Socket]::new('InterNetwork', 'Dgram', 'Udp')
$job = $null
try {
    foreach ($socket in @($left, $right)) {
        $socket.Bind([Net.IPEndPoint]::new([Net.IPAddress]::Loopback, 0))
    }
    $left.Connect($right.LocalEndPoint)
    $right.Connect($left.LocalEndPoint)
    $job = Start-ThreadJob -ArgumentList $tool, $right -ScriptBlock {
        param($Path, $Endpoint)
        . $Path -LocalAddress 127.0.0.1 -PeerAddress 127.0.0.1
        Invoke-YqPairExchange $Endpoint 8000
    }
    $a = Invoke-YqPairExchange $left 8000
    # Keep one cleanup owner even when receiving a terminating worker error.
    $b = Receive-Job -Job $job -Wait
    Assert-YqFixture ($a.pairId -cmatch '^[A-F0-9]{16}$' -and $a.pairId -ceq $b.pairId) 'same ephemeral pair identifier'
    Assert-YqFixture ($a.localRunId -ceq $b.peerRunId -and $a.peerRunId -ceq $b.localRunId -and
        $a.localRunId -cne $a.peerRunId) 'reciprocal run identifiers'
    # Prior-run replies, unrelated bytes and a bare challenge must not pass.
    foreach ($line in @('invalid', ('YQG1 Q ' + 'f' * 32), ('YQG1 A ' + 'e' * 32 + ' ' + 'f' * 32))) {
        [void]$right.Send([Text.Encoding]::ASCII.GetBytes($line))
    }
    $timedOut = $false
    try { [void](Invoke-YqPairExchange $left 700) }
    catch { $timedOut = $_.Exception.Message -eq 'exchange-timeout' }
    Assert-YqFixture $timedOut 'no fresh reply'
} finally {
    $left.Dispose()
    $right.Dispose()
    if ($job) { Remove-Job -Job $job -Force }
}

# Offline fixture records use the identifiers from the loopback exchange.
# Fixed timestamps are intentional, and all fixture files are ephemeral.
function New-YqFixtureRecord($Run) {
    return @{
        schema = 'yqdesk.gnb-pair.v2'
        localRunId = $Run.localRunId; peerRunId = $Run.peerRunId; pairId = $Run.pairId
        overlayVerified = $true; underlayDirectVerified = $false; failure = $null
        startedUnixMs = 1700000000000L; finishedUnixMs = 1700000006000L
        servicePeer = 'reported-direct'; serviceSampleUnixMs = 1700000001000L
    }
}
$fileA = [IO.Path]::GetTempFileName()
$fileB = [IO.Path]::GetTempFileName()
try {
    $recordA = New-YqFixtureRecord $a
    $recordB = New-YqFixtureRecord $b
    function Write-YqFixture([string]$Path, $Record) {
        [IO.File]::WriteAllText($Path, ($Record | ConvertTo-Json -Compress))
    }
    Write-YqFixture $fileA $recordA
    Write-YqFixture $fileB $recordB
    $result = Compare-YqPairReports $fileA $fileB $false
    Assert-YqFixture ($result.overlayPairVerified -and !$result.crossNetworkOverlayAccepted -and
        $result.bothServicesReportDirect -and !$result.underlayDirectVerified) 'manual network confirmation required'
    $result = Compare-YqPairReports $fileB $fileA $true
    Assert-YqFixture ($result.crossNetworkOverlayAccepted -and !$result.underlayDirectVerified) 'symmetric offline comparison'
    # Process boundary matters. The pending case must never exit successfully.
    $cli = pwsh -NoProfile -File $compare -First $fileA -Second $fileB
    Assert-YqFixture ($LASTEXITCODE -eq 2 -and ($cli | ConvertFrom-Json).overlayPairVerified) 'CLI pending'
    $cli = pwsh -NoProfile -File $compare -First $fileA -Second $fileB -ConfirmSeparateNetworks
    Assert-YqFixture ($LASTEXITCODE -eq 0 -and ($cli | ConvertFrom-Json).crossNetworkOverlayAccepted) 'CLI confirmed fixture'
    $cli = pwsh -NoProfile -File $compare -First $fileA -ConfirmSeparateNetworks
    Assert-YqFixture ($LASTEXITCODE -eq 1 -and ($cli | ConvertFrom-Json).failure -eq 'missing-report') 'CLI missing'
    $cli = pwsh -NoProfile -File $tool -LocalAddress 127.0.0.1 -PeerAddress 127.0.0.2 -ReportPath $fileA
    Assert-YqFixture ($LASTEXITCODE -eq 1 -and ($cli | ConvertFrom-Json).failure -eq 'report-write-failed') 'refuse overwrite'
    Assert-YqFixture ((Compare-YqPairReports $fileA $fileB $false).overlayPairVerified) 'original file preserved'
    Assert-YqFixture (!(Compare-YqPairReports $fileA '' $true).overlayPairVerified) 'missing report'
    Assert-YqFixture ((Compare-YqPairReports $fileA $fileA $true).failure -eq 'same-endpoint') 'same path'
    Write-YqFixture $fileB $recordA
    Assert-YqFixture ((Compare-YqPairReports $fileA $fileB $true).failure -eq 'same-endpoint') 'copied report'
    foreach ($change in @(
        @{ overlayVerified = $false }, @{ overlayVerified = 'false' }, @{ failure = 'exchange-timeout' },
        @{ schema = 'old' }, @{ pairId = 'invalid' }, @{ localRunId = ('0' * 32) },
        @{ underlayDirectVerified = $true }, @{ servicePeer = 'true' }, @{ extra = $true },
        @{ serviceSampleUnixMs = 1700000000999L }, @{ serviceSampleUnixMs = 1700000006001L },
        @{ serviceSampleUnixMs = $null }, @{ servicePeer = 'unknown' },
        @{ startedUnixMs = 1L },
        @{ startedUnixMs = 250000000000000L; finishedUnixMs = 250000000005000L; serviceSampleUnixMs = 250000000003000L },
        @{ startedUnixMs = 1700000006000L; finishedUnixMs = 1700000009000L; serviceSampleUnixMs = 1700000007000L },
        @{ startedUnixMs = 1700000007000L; finishedUnixMs = 1700000006000L }
    )) {
        $mutant = $recordB.Clone()
        foreach ($key in $change.Keys) { $mutant[$key] = $change[$key] }
        Write-YqFixture $fileB $mutant
        $result = Compare-YqPairReports $fileA $fileB $true
        Assert-YqFixture (!$result.overlayPairVerified -and !$result.crossNetworkOverlayAccepted) "reject $($change.Keys)"
    }
    foreach ($raw in @('{}','[]','broken',('{"pairId":"bogus",' + ($recordB | ConvertTo-Json -Compress).Substring(1)))) {
        [IO.File]::WriteAllText($fileB, $raw)
        Assert-YqFixture (!(Compare-YqPairReports $fileA $fileB $true).overlayPairVerified) 'malformed or duplicate JSON'
    }
    foreach ($state in @('not-reported-direct','unknown')) {
        $recordB.servicePeer = $state
        if ($state -eq 'unknown') { $recordB.serviceSampleUnixMs = $null }
        Write-YqFixture $fileB $recordB
        $result = Compare-YqPairReports $fileA $fileB $true
        Assert-YqFixture ($result.overlayPairVerified -and !$result.bothServicesReportDirect) "one-sided $state"
    }
    $recordA.pairId = $recordB.pairId = '0000000000000000'
    Write-YqFixture $fileA $recordA
    Write-YqFixture $fileB $recordB
    Assert-YqFixture ((Compare-YqPairReports $fileA $fileB $true).failure -eq 'invalid-pair-id') 'edited shared ID'
    $failedReport = [IO.Path]::Combine([IO.Path]::GetTempPath(), ([guid]::NewGuid().ToString('N') + '.json'))
    try {
        $cli = pwsh -NoProfile -File $tool -LocalAddress 127.0.0.1 -PeerAddress 127.0.0.2 -ReportPath $failedReport
        Assert-YqFixture ($LASTEXITCODE -eq 1 -and ($cli | ConvertFrom-Json).failure -in 'invalid-address','windows-required') 'safe invalid local probe'
        Assert-YqFixture ([IO.File]::ReadAllText($failedReport) -ceq $cli) 'failure written without diagnostics'
        Assert-YqFixture (!(Compare-YqPairReports $fileA $failedReport $true).overlayPairVerified) 'cannot promote failed report'
    } finally {
        if (Test-Path -LiteralPath $failedReport -PathType Leaf) { Remove-Item -LiteralPath $failedReport }
    }
} finally {
    Remove-Item -LiteralPath $fileA, $fileB -Force
}
Write-Host 'GNB pair fixtures passed (simulated route/status, loopback UDP and offline reports only).'
