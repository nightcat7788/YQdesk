#Requires -Version 7.2
# Validate five locally collected reports against the two exact lab builds.
# This is a consistency check. It never starts an installer or attests the
# provenance of a report. The original lab logs are still required.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$ReportDir,
    [string]$OutputDir = (Join-Path $PSScriptRoot '../../current'),
    [string]$PreviousDir = (Join-Path $PSScriptRoot '../../previous')
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'test-package-common.ps1')
$old = Read-LabPackage $PreviousDir -Previous
$new = Read-LabPackage $OutputDir
Assert-UpgradePair $old $new
$guard = [bool](Test-DowngradeGuard $old)
$expected = @{
    previous=$old.Hash; current=$new.Hash
    previousPortable=$old.PortableHash; currentPortable=$new.PortableHash
    previousBuild=$old.Build; currentBuild=$new.Build
}
$reports = @{}
foreach ($phase in 'CurrentUser','Preflight','Install','AfterReboot','Uninstall') {
    $path = Join-Path $ReportDir "$phase.json"
    $r = Get-Content -LiteralPath $path -Raw -Encoding utf8 | ConvertFrom-Json -AsHashtable
    if ($r -isnot [System.Collections.IDictionary] -or $r.phase -isnot [string] -or $r.phase -cne $phase) {
        throw "Wrong report for $phase"
    }
    foreach ($key in $expected.Keys) {
        if ($r[$key] -isnot [string] -or $r[$key] -cne $expected[$key]) {
            throw "$phase mismatched $key"
        }
    }
    $reports[$phase] = $r
    if ($phase -eq 'Preflight') {
        if ($r.readyForInstall -isnot [bool] -or !$r.readyForInstall -or
            $r.blockers -isnot [array] -or $r.blockers.Count -ne 0 -or
            $r.downgradeGuardAvailable -isnot [bool] -or $r.downgradeGuardAvailable -ne $guard) {
            throw 'Preflight did not qualify the lab'
        }
        continue
    }
    if ($r.downgradeRejectionTested -isnot [bool] -or $r.downgradeRejectionTested -ne $guard) {
        throw "$phase downgrade check mismatch"
    }
    if ($phase -eq 'CurrentUser') {
        if ($r.upgradeTested -isnot [bool] -or !$r.upgradeTested) { throw 'Missing current-user upgrade' }
        continue
    }
    if ($r.boot -isnot [long] -or $r.boot -le 0 -or
        $r.identityAndAccessVerified -isnot [bool] -or !$r.identityAndAccessVerified) {
        throw "$phase lacks boot, identity or access verification"
    }
    if ($phase -eq 'Uninstall') {
        if ($r.serviceRemoved -isnot [bool] -or !$r.serviceRemoved) { throw 'Service removal not verified' }
    } else {
        foreach ($key in 'signedDll','runningDriver','adapterCycleVerified') {
            if ($r.wintun[$key] -isnot [bool] -or !$r.wintun[$key]) { throw "$phase lacks Wintun $key" }
        }
        if ($r.wintun.version -isnot [string] -or $r.wintun.version -notmatch '^[0-9]+\.[0-9]+$') {
            throw "$phase lacks a running Wintun version"
        }
    }
}
if ($reports.AfterReboot.boot -le $reports.Install.boot -or $reports.Uninstall.boot -ne $reports.AfterReboot.boot) {
    throw 'Inconsistent restart or uninstall sequence'
}
Write-Output "Five Windows reports agree for $($old.Build) to $($new.Build). Check the original machine logs before sign-off."
