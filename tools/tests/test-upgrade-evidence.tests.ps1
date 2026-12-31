#Requires -Version 7.2
# Generate synthetic reports in a temporary directory. Never install a build.
[CmdletBinding()]
param([Parameter(Mandatory)][string]$OutputDir, [Parameter(Mandatory)][string]$PreviousDir)
$ErrorActionPreference='Stop'
$base = Join-Path $PSScriptRoot '../../packaging/windows'
. (Join-Path $base 'test-package-common.ps1')
$old = Read-LabPackage $PreviousDir -Previous
$new = Read-LabPackage $OutputDir
Assert-UpgradePair $old $new
$guard = [bool](Test-DowngradeGuard $old)
$dir = Join-Path ([IO.Path]::GetTempPath()) ('yq-report-fixture-' + [guid]::NewGuid())
$common = @{
    previous=$old.Hash; current=$new.Hash
    previousPortable=$old.PortableHash; currentPortable=$new.PortableHash
    previousBuild=$old.Build; currentBuild=$new.Build
}
$wintun = @{signedDll=$true; runningDriver=$true; adapterCycleVerified=$true; version='0.14'}
$install = @{identityAndAccessVerified=$true; downgradeRejectionTested=$guard}
$fixtures = @{
    'CurrentUser' = @{upgradeTested=$true; downgradeRejectionTested=$guard}
    'Preflight' = @{readyForInstall=$true; blockers=@(); downgradeGuardAvailable=$guard}
    'Install' = $install + @{boot=100; wintun=$wintun}
    'AfterReboot' = $install + @{boot=200; wintun=$wintun}
    'Uninstall' = $install + @{boot=200; serviceRemoved=$true}
}
function Write-YqFixture([string]$Phase, [hashtable]$Overrides) {
    $r = $common + $fixtures[$Phase] + @{phase=$Phase}
    foreach ($k in $Overrides.Keys) { $r[$k]=$Overrides[$k] }
    $r | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $dir "$Phase.json")
}
function Test-YqFixture([bool]$Success) {
    $passed = $false
    try {
        $null = & (Join-Path $base 'test-upgrade-evidence.ps1') -ReportDir $dir -OutputDir $OutputDir -PreviousDir $PreviousDir
        $passed = $true
    } catch {
        if ($Success) { throw }
    }
    if ($passed -ne $Success) { throw 'Invalid report set was accepted.' }
}
try {
    [void](New-Item -Type Directory -Path $dir)
    Test-YqFixture $false
    foreach ($phase in $fixtures.Keys) { Write-YqFixture $phase @{} }
    Test-YqFixture $true
    foreach ($case in @(
        @('CurrentUser', @{upgradeTested=$false}),
        @('Preflight', @{blockers=@('existing-service')}),
        @('Install', @{current=$old.Hash}),
        @('Install', @{identityAndAccessVerified='false'}),
        @('AfterReboot', @{boot=100}),
        @('AfterReboot', @{wintun=@{signedDll=$true; runningDriver=$true; adapterCycleVerified=$false; version='0.14'}}),
        @('Uninstall', @{boot=201}),
        @('Uninstall', @{serviceRemoved=$false}),
        @('Uninstall', @{downgradeRejectionTested=(!$guard)})
    )) {
        Write-YqFixture $case[0] $case[1]
        Test-YqFixture $false
        Write-YqFixture $case[0] @{}
    }
    Test-YqFixture $true
    Write-Output 'Windows report consistency fixtures passed (simulated reports only).'
} finally {
    foreach ($phase in $fixtures.Keys) {
        $path=Join-Path $dir "$phase.json"
        if (Test-Path -LiteralPath $path) { Remove-Item -LiteralPath $path }
    }
    [IO.Directory]::Delete($dir)
}
