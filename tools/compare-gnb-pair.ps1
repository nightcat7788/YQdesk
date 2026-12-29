#Requires -Version 7.0
<#
Compare two local reports without sending traffic or reading machine state.
0 = matching overlay and operator-confirmed independent networks
2 = matching overlay, awaiting independent network confirmation
1 = missing, failed, invalid or mismatched evidence
#>
[CmdletBinding()]
param([string]$First, [string]$Second, [switch]$ConfirmSeparateNetworks)

function Read-YqPairRecord([string]$Path) {
    if ([string]::IsNullOrWhiteSpace($Path)) { throw 'missing-report' }
    $file = [IO.FileInfo]::new([IO.Path]::GetFullPath($Path, $PWD.Path))
    if (!$file.Exists) { throw 'missing-report' }
    if ($file.Length -gt 8192) { throw 'invalid-report' }
    $doc = [Text.Json.JsonDocument]::Parse([IO.File]::ReadAllText($file.FullName))
    try {
        # Preserve JSON types and reject duplicate fields rather than taking
        # the last value or coercing a string such as "false" to a boolean.
        $record = @{}
        foreach ($field in $doc.RootElement.EnumerateObject()) {
            $key = $field.Name
            if ($record.ContainsKey($key)) { throw 'invalid-report' }
            $value = $field.Value
            $record[$key] = switch -CaseSensitive ($key) {
                { $_ -cin 'schema','localRunId','peerRunId','pairId','servicePeer','failure' } { $value.GetString() }
                { $_ -cin 'overlayVerified','underlayDirectVerified' } { $value.GetBoolean() }
                { $_ -cin 'startedUnixMs','finishedUnixMs','serviceSampleUnixMs' } {
                    if ($value.ValueKind -ne 'Null') { $value.GetInt64() }
                }
                default { throw 'invalid-report' }
            }
        }
    } finally { $doc.Dispose() }
    if ($record.Count -ne 11 -or $record.schema -cne 'yqdesk.gnb-pair.v2' -or
        !$record.overlayVerified -or $record.underlayDirectVerified -or $null -ne $record.failure -or
        $record.localRunId -cnotmatch '\A[A-F0-9]{32}\z' -or $record.peerRunId -cnotmatch '\A[A-F0-9]{32}\z' -or
        $record.localRunId -ceq $record.peerRunId -or $record.pairId -cnotmatch '\A[A-F0-9]{16}\z' -or
        $record.servicePeer -cnotin 'unknown','reported-direct','not-reported-direct' -or
        $record.startedUnixMs -le 0 -or $record.finishedUnixMs -le $record.startedUnixMs -or
        $record.finishedUnixMs -gt [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() -or
        $record.finishedUnixMs - $record.startedUnixMs -gt 90000) { throw 'invalid-report' }

    if ($record.servicePeer -ceq 'unknown') {
        if ($null -ne $record.serviceSampleUnixMs) { throw 'invalid-service-sample' }
    } elseif ($record.serviceSampleUnixMs -lt $record.startedUnixMs -or
        $record.serviceSampleUnixMs -gt $record.finishedUnixMs -or
        $record.finishedUnixMs - $record.serviceSampleUnixMs -gt 5000) {
        throw 'invalid-service-sample'
    }
    return $record
}

function Compare-YqPairReports([string]$A, [string]$B, [bool]$Independent) {
    $ErrorActionPreference = 'Stop'
    $result = [ordered]@{
        overlayPairVerified = $false
        pairId = $null
        bothServicesReportDirect = $false
        separateNetworksConfirmedByOperator = $Independent
        crossNetworkOverlayAccepted = $false
        underlayDirectVerified = $false
        failure = $null
    }
    try {
        $left = Read-YqPairRecord $A
        $right = Read-YqPairRecord $B
        if ($left.localRunId -ceq $right.localRunId) { throw 'same-endpoint' }
        if ($left.localRunId -cne $right.peerRunId -or $left.peerRunId -cne $right.localRunId -or
            $left.pairId -cne $right.pairId) { throw 'different-exchanges' }
        $pair = (@($left.localRunId, $right.localRunId) | Sort-Object -Culture 'en-US') -join ''
        $hash = [Security.Cryptography.SHA256]::Create()
        try {
            $bytes = $hash.ComputeHash([Text.Encoding]::ASCII.GetBytes($pair))
            if ([BitConverter]::ToString($bytes, 0, 8).Replace('-', '') -cne $left.pairId) { throw 'invalid-pair-id' }
        } finally { $hash.Dispose() }
        if ($left.finishedUnixMs -le $right.startedUnixMs -or $right.finishedUnixMs -le $left.startedUnixMs) {
            throw 'no-time-overlap'
        }
        $result.overlayPairVerified = $true
        $result.pairId = $left.pairId
        $result.bothServicesReportDirect = $left.servicePeer -ceq 'reported-direct' -and $right.servicePeer -ceq 'reported-direct'
        $result.crossNetworkOverlayAccepted = $Independent
    } catch {
        $result.failure = if ($_.Exception.Message -cin 'missing-report','invalid-service-sample',
            'same-endpoint','different-exchanges','invalid-pair-id','no-time-overlap') {
            $_.Exception.Message
        } else { 'invalid-report' }
    }
    return $result
}

if ($MyInvocation.InvocationName -ne '.') {
    $result = Compare-YqPairReports $First $Second $ConfirmSeparateNetworks.IsPresent
    $result | ConvertTo-Json -Compress
    if (!$result.overlayPairVerified) { exit 1 }
    if (!$result.crossNetworkOverlayAccepted) { exit 2 }
}
