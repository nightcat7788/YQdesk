#Requires -Version 7.2
# Validate the archive against this checkout before running only local, synthetic tests.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$PackageDir,
    [string]$OutputDir = (Join-Path $PSScriptRoot '../../dist'),
    [switch]$FixtureOnly
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$root = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../..'))
. (Join-Path $root 'packaging/windows/test-package-common.ps1')
$package = Read-LabPackage $PackageDir
if (!$FixtureOnly -and $package.Build -notmatch '^0\.5\.0\+\d+$') { throw 'Expected a 0.5.0 field build.' }
$path = if ($FixtureOnly) {
    Join-Path $root 'dist/rc23-qa/field-fixture/FIXTURE-ONLY.zip'
} else {
    Join-Path $OutputDir 'YQdesk-0.5.0-rc2-rc3-field.zip'
}
$kit = Get-Item -LiteralPath $path
$hash = (Get-FileHash -LiteralPath $kit.FullName).Hash.ToLowerInvariant()
if ([IO.File]::ReadAllText("$($kit.FullName).sha256") -cne "$hash  $($kit.Name)`n") { throw 'Kit digest mismatch.' }
$scripts = 'tools/test-gnb-pair.ps1','tools/compare-gnb-pair.ps1','tools/test-gnb-pair-macos.py','tools/check_gnb_udp.py'
$forms = 'udp-events.csv','network.csv','sessions.csv','performance.csv','resources.csv'
$payload = $scripts + $forms + @('LICENSE','README.zh-CN.md','candidate.json')
$archive = [IO.Compression.ZipFile]::OpenRead($kit.FullName)
try {
    if (Compare-Object ($payload + 'SHA256SUMS.txt') $archive.Entries.FullName -CaseSensitive) {
        throw 'Unexpected or missing field kit entries.'
    }
} finally { $archive.Dispose() }

$temp = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
$work = Join-Path $temp ('yq-field-' + [Guid]::NewGuid().ToString('N'))
if (Test-Path -LiteralPath $work) { throw 'Temporary directory already exists.' }
try {
    [IO.Compression.ZipFile]::ExtractToDirectory($kit.FullName, $work)
    $sums = @(Get-Content -LiteralPath (Join-Path $work 'SHA256SUMS.txt'))
    if ($sums.Count -ne $payload.Count) { throw 'Wrong number of field kit hashes.' }
    foreach ($file in $payload) {
        $extracted = Join-Path $work $file
        $digest = (Get-FileHash -LiteralPath $extracted).Hash.ToLowerInvariant()
        if ("$digest  $file" -cnotin $sums) { throw "Digest mismatch for $file" }
        if ($file -in $forms) {
            if (@(Get-Content -LiteralPath $extracted).Count -ne 1 -or (Import-Csv -LiteralPath $extracted)) {
                throw "Expected a blank CSV form: $file"
            }
        } elseif ($file -ceq 'candidate.json') {
            $candidate = Get-Content -Raw -LiteralPath $extracted | ConvertFrom-Json
            if ($candidate.gnbVersion -cne '1.7.0' -or $candidate.gnbProtocol -cne '1.7.0' -or
                $candidate.gnbSHA256 -cne $package.Files['gnb/gnb.exe'] -or
                $candidate.gnbCtlSHA256 -cne $package.Files['gnb/gnb_ctl.exe']) { throw 'Engine mismatch.' }
            if ($candidate.build -cne $package.Build -or $candidate.fixtureOnly -isnot [bool] -or
                $candidate.fixtureOnly -ne $FixtureOnly.IsPresent -or $candidate.installerSHA256 -cne $package.Hash -or
                $candidate.portableSHA256 -cne $package.PortableHash) { throw 'Candidate mismatch.' }
        } else {
            $source = if ($file -ceq 'README.zh-CN.md') { 'docs/review-0.5/rc2-rc3-field.zh-CN.md' } else { $file }
            if ((Get-FileHash -LiteralPath (Join-Path $root $source)).Hash -ne $digest) { throw "Checkout mismatch for $file" }
        }
    }
    $tests = New-Item -Path (Join-Path $work 'tools/tests') -ItemType Directory
    foreach ($test in 'test-gnb-pair.tests.ps1','test-gnb-pair-interop.tests.ps1','test_gnb_pair_macos.py','test_gnb_udp.py') {
        $run = Join-Path $tests.FullName $test
        Copy-Item -LiteralPath (Join-Path $PSScriptRoot $test) -Destination $run
        if ($test.EndsWith('.ps1')) { pwsh -NoProfile -File $run }
        else { python -B -m unittest discover -s $tests.FullName -p $test }
        if ($LASTEXITCODE -ne 0) { throw "Failed extracted fixture: $test" }
    }
    Write-Output "Verified $($kit.Name) against $($package.Build) on loopback only."
} finally {
    if ((Split-Path -Parent $work) -eq $temp.TrimEnd('\','/') -and
        (Split-Path -Leaf $work) -match '^yq-field-[0-9a-f]{32}$' -and (Test-Path -LiteralPath $work)) {
        Remove-Item -LiteralPath $work -Recurse -Force
    }
}
