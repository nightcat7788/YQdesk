#Requires -Version 7.0
<#
Run on both authorized Windows peers with LocalAddress and PeerAddress swapped.
Only checks the selected GNB overlay. No firewall, service or route changes.
See docs/review-0.5/gnb-pair.zh-CN.md for interpretation and limitations.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$LocalAddress,
    [Parameter(Mandatory)][string]$PeerAddress,
    [string]$InterfaceAlias = 'P2PNet',
    [ValidateRange(1024, 65535)][int]$Port = 49372,
    [ValidateRange(5, 90)][int]$TimeoutSeconds = 30,
    [string]$ReportPath
)

function Test-YqPairAddress([string]$Address) {
    $ip = $null
    return [Net.IPAddress]::TryParse($Address, [ref]$ip) -and $ip.ToString() -ceq $Address -and
        $Address -cmatch '^(10\.|172\.(1[6-9]|2[0-9]|3[01])\.|192\.168\.)'
}

function Test-YqPairDestination([string]$Peer, [string]$Prefix) {
    # Validate the host portion against the selected route, not a guessed /24.
    if ($Prefix -cnotmatch '^([0-9.]+)/([1-9]|[12][0-9]|3[0-2])$') { return $false }
    $size = 1L -shl (32 - [int]$Matches[2])
    $network = [Net.IPAddress]::Parse($Matches[1]).GetAddressBytes()
    $address = [Net.IPAddress]::Parse($Peer).GetAddressBytes()
    [array]::Reverse($network)
    [array]::Reverse($address)
    $offset = [long][BitConverter]::ToUInt32($address, 0) - [BitConverter]::ToUInt32($network, 0)
    return $offset -ge 0 -and $offset -lt $size -and
        ($size -le 2 -or ($offset -gt 0 -and $offset -lt ($size - 1)))
}

function Get-YqPairInterface([string]$Local, [string]$Peer, [string]$Alias) {
    $addresses = @(Get-NetIPAddress -AddressFamily IPv4 -ErrorAction Stop)
    if ($addresses.IPAddress -contains $Peer) { throw 'peer-is-local' }
    $matchesLocal = @($addresses | Where-Object { $_.IPAddress -eq $Local })
    if ($matchesLocal.Count -ne 1 -or $matchesLocal[0].AddressState -ne 'Preferred' -or
        $matchesLocal[0].InterfaceAlias -ne $Alias) { throw 'address-mismatch' }

    $index = [int]$matchesLocal[0].InterfaceIndex
    $adapter = Get-NetAdapter -InterfaceIndex $index -IncludeHidden -ErrorAction Stop
    if ($adapter.Status -ne 'Up' -or [IO.Path]::GetFileName($adapter.DriverFileName) -ine 'wintun.sys') {
        throw 'adapter-mismatch'
    }

    # Query without forcing the source or interface. Reject a competing LAN,
    # a default gateway, or an ambiguous route before creating any socket.
    $choice = @(Find-NetRoute -RemoteIPAddress $Peer -ErrorAction Stop)
    $source = @($choice | Where-Object { $_.PSObject.Properties['IPAddress'] })
    $route = @($choice | Where-Object { $_.PSObject.Properties['DestinationPrefix'] })
    if ($source.Count -ne 1 -or $source[0].IPAddress -ne $Local -or $source[0].InterfaceIndex -ne $index -or
        $route.Count -ne 1 -or $route[0].InterfaceIndex -ne $index -or
        $route[0].NextHop -ne '0.0.0.0' -or !(Test-YqPairDestination $Peer $route[0].DestinationPrefix)) {
        throw 'route-mismatch'
    }
    return $index
}

function New-YqPairSocket([string]$Local, [string]$Peer, [int]$Number, [int]$Index) {
    $socket = [Net.Sockets.Socket]::new('InterNetwork', 'Dgram', 'Udp')
    try {
        $socket.ExclusiveAddressUse = $true
        # Windows ws2ipdef.h IP_UNICAST_IF = 31. It takes a network-order index.
        $socket.SetSocketOption([Net.Sockets.SocketOptionLevel]::IP, [Net.Sockets.SocketOptionName]31,
            [Net.IPAddress]::HostToNetworkOrder($Index))
        $socket.Bind([Net.IPEndPoint]::new([Net.IPAddress]::Parse($Local), $Number))
        # A connected UDP socket accepts datagrams only from this IP and port.
        $socket.Connect([Net.IPAddress]::Parse($Peer), $Number)
        return $socket
    } catch {
        $socket.Dispose()
        throw 'socket-unavailable'
    }
}

function New-YqPairIdentity([string]$Nonce, [string]$PeerNonce) {
    # No addresses, stable machine identifiers, or raw challenges in reports.
    $hash = [Security.Cryptography.SHA256]::Create()
    try {
        $ids = foreach ($value in @($Nonce, $PeerNonce)) {
            $bytes = $hash.ComputeHash([Text.Encoding]::ASCII.GetBytes($value))
            [BitConverter]::ToString($bytes, 0, 16).Replace('-', '')
        }
        $pair = ($ids | Sort-Object -Culture 'en-US') -join ''
        $digest = $hash.ComputeHash([Text.Encoding]::ASCII.GetBytes($pair))
        return @{
            localRunId = $ids[0]
            peerRunId = $ids[1]
            pairId = [BitConverter]::ToString($digest, 0, 8).Replace('-', '')
        }
    } finally { $hash.Dispose() }
}

function Invoke-YqPairExchange([Net.Sockets.Socket]$Socket, [int]$TimeoutMs) {
    # Both endpoints send a challenge. Each reply must include the challenge
    # issued here and the one received from that same peer in this run.
    $nonce = [guid]::NewGuid().ToString('N')
    $question = [Text.Encoding]::ASCII.GetBytes("YQG1 Q $nonce")
    $buffer = [byte[]]::new(128)
    $peerNonce = $null
    $nextQuestion = 0
    $nextAnswer = 0
    $confirmed = $null
    $clock = [Diagnostics.Stopwatch]::StartNew()
    while ($clock.ElapsedMilliseconds -lt $TimeoutMs) {
        $now = $clock.ElapsedMilliseconds
        # Allow retries after a lost reply and one 2.5 s service sample.
        if ($null -ne $confirmed -and $now - $confirmed -ge 2800) { break }
        try {
            if ($now -ge $nextQuestion) {
                $nextQuestion = $now + 500
                [void]$Socket.Send($question)
            }
            if (!$Socket.Poll(100000, [Net.Sockets.SelectMode]::SelectRead)) { continue }
            $length = $Socket.Receive($buffer)
            $line = [Text.Encoding]::ASCII.GetString($buffer, 0, $length)
            if ($line -cmatch '\AYQG1 Q ([0-9a-f]{32})\z' -and $Matches[1] -cne $nonce -and $now -ge $nextAnswer) {
                $candidate = $Matches[1]
                $nextAnswer = $now + 250
                [void]$Socket.Send([Text.Encoding]::ASCII.GetBytes("YQG1 A $candidate $nonce"))
                if ($candidate -cne $peerNonce) {
                    $peerNonce = $candidate
                    $confirmed = $null
                }
            } elseif ($peerNonce -and $line.Equals("YQG1 A $nonce $peerNonce", [StringComparison]::Ordinal) -and $null -eq $confirmed) {
                $confirmed = $clock.ElapsedMilliseconds
            }
        } catch [Net.Sockets.SocketException] {
            # On Windows, ICMP unreachable can arrive before the peer starts.
            if ($_.Exception.SocketErrorCode -notin 'ConnectionReset','ConnectionRefused','MessageSize') { throw }
        }
    }
    if ($null -eq $confirmed) { throw 'exchange-timeout' }
    return New-YqPairIdentity $nonce $peerNonce
}

function Get-YqPairReport($Status, [string]$Local, [string]$Peer, [long]$StartedMs, [long]$NowMs) {
    # ServiceGnbStatus is the sanitized projection. Never read gnb.map or
    # invoke gnb_ctl, which can emit key material and public endpoint details.
    # Reject legacy service reports without an associated configuration.
    # Keep the same freshness bound as service_host::STATUS_FRESHNESS_MS.
    [uint64]$config = 0
    [uint64]$node = 0
    [uint64]$remote = 0
    if ([string]$Status.configurationId -cnotmatch '\A[1-9][0-9]{0,19}\z' -or
        ![uint64]::TryParse([string]$Status.configurationId, [ref]$config) -or
        ($Status.updatedUnixMs -isnot [long] -and $Status.updatedUnixMs -isnot [int]) -or
        $Status.running -isnot [bool] -or !$Status.running -or $Status.statusKind -cne 'ok' -or
        $Status.binaryFound -isnot [bool] -or !$Status.binaryFound -or
        $Status.wintunFound -isnot [bool] -or !$Status.wintunFound -or
        ($Status.pid -isnot [int] -and $Status.pid -isnot [long]) -or $Status.pid -le 0 -or
        ![uint64]::TryParse([string]$Status.localNodeId, [ref]$node) -or !$node -or
        $Status.virtualIp -cne $Local -or $Status.updatedUnixMs -lt $StartedMs -or
        $Status.updatedUnixMs -gt $NowMs -or $NowMs - $Status.updatedUnixMs -gt 5000) { return 'unknown' }
    $peers = @($Status.peers | Where-Object { $_.virtualIp -ceq $Peer })
    if ($peers.Count -ne 1 -or $peers[0].direct -isnot [bool] -or
        ![uint64]::TryParse([string]$peers[0].nodeId, [ref]$remote) -or !$remote -or
        $remote -eq $node) { return 'unknown' }
    if ($peers[0].direct) { return 'reported-direct' }
    return 'not-reported-direct'
}

function Invoke-YqPairCheck {
    $ErrorActionPreference = 'Stop'
    $WarningPreference = 'SilentlyContinue'
    $VerbosePreference = 'SilentlyContinue'
    $result = [ordered]@{
        schema = 'yqdesk.gnb-pair.v2'
        overlayVerified = $false
        pairId = $null
        localRunId = $null
        peerRunId = $null
        startedUnixMs = $null
        finishedUnixMs = $null
        servicePeer = 'unknown'
        serviceSampleUnixMs = $null
        underlayDirectVerified = $false
        failure = $null
    }
    try {
        if (!$IsWindows) { throw 'windows-required' }
        if (!(Test-YqPairAddress $LocalAddress) -or !(Test-YqPairAddress $PeerAddress) -or
            $LocalAddress -eq $PeerAddress) { throw 'invalid-address' }
        $index = Get-YqPairInterface $LocalAddress $PeerAddress $InterfaceAlias
        $socket = New-YqPairSocket $LocalAddress $PeerAddress $Port $index
        $started = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
        try { $id = Invoke-YqPairExchange $socket ($TimeoutSeconds * 1000) }
        finally { $socket.Dispose() }
        if ($index -ne (Get-YqPairInterface $LocalAddress $PeerAddress $InterfaceAlias)) { throw 'route-mismatch' }
        $status = $null
        try {
            $file = Join-Path $env:ProgramData 'YQdesk/gnb_status.json'
            $status = Get-Content -LiteralPath $file -Raw | ConvertFrom-Json
        } catch { $status = $null }
        $now = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
        if ($now -le $started) { throw 'clock-mismatch' }
        # A report cannot span longer than the longest supported probe.
        if ($now - $started -gt 90000) { throw 'exchange-timeout' }
        $result.overlayVerified = $true
        $result.pairId = $id.pairId
        $result.localRunId = $id.localRunId
        $result.peerRunId = $id.peerRunId
        $result.startedUnixMs = $started
        $result.finishedUnixMs = $now
        if ($null -ne $status) {
            try {
                $result.servicePeer = Get-YqPairReport $status $LocalAddress $PeerAddress $started $now
                if ($result.servicePeer -ne 'unknown') { $result.serviceSampleUnixMs = $status.updatedUnixMs }
            } catch { $result.servicePeer = 'unknown' }
        }
    } catch {
        $result.failure = switch -Exact ($_.Exception.Message) {
            'windows-required' { 'windows-required' }
            'invalid-address' { 'invalid-address' }
            'peer-is-local' { 'peer-is-local' }
            'address-mismatch' { 'address-mismatch' }
            'adapter-mismatch' { 'adapter-mismatch' }
            'route-mismatch' { 'route-mismatch' }
            'socket-unavailable' { 'socket-unavailable' }
            'exchange-timeout' { 'exchange-timeout' }
            'clock-mismatch' { 'clock-mismatch' }
            default { 'network-check-failed' }
        }
    }
    return $result
}

if ($MyInvocation.InvocationName -ne '.') {
    $out = $null
    try {
        if ($ReportPath) {
            # Reserve a new file before sending anything. A previous run is never overwritten.
            $path = [IO.Path]::GetFullPath($ReportPath, $PWD.Path)
            $out = [IO.File]::Open($path, 'CreateNew', 'Write', 'None')
        }
        $result = Invoke-YqPairCheck
        $json = $result | ConvertTo-Json -Compress
        if ($out) {
            $bytes = [Text.Encoding]::UTF8.GetBytes($json)
            $out.Write($bytes, 0, $bytes.Length)
            $out.Flush()
        }
    } catch {
        Write-Output '{"overlayVerified":false,"failure":"report-write-failed"}'
        exit 1
    } finally {
        if ($out) { $out.Dispose() }
    }
    Write-Output $json
    if (!$result.overlayVerified) { exit 1 }
}
