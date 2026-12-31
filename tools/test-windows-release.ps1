#Requires -Version 7.0
<#
.SYNOPSIS
Verify a signed Windows release offline from the publishing workflow.
.DESCRIPTION
Use a clean checkout of the accepted tag. Retain the signed Flutter runner and
three signed Rust binaries in their Release directories. Build both packages
with package.ps1 -ForDistribution, sign the installer, then refresh SHA256SUMS.txt.
Test these exact signed files. Take the two accepted hashes from the separate
acceptance record, never from the package under review. Supply the approved
YQDESK_GNB_REDISTRIBUTION_SHA256 and YQDESK_WINDOWS_SIGNER_SHA256 (certificate
DER digest) through the environment. No file is installed, signed or published.
Only after success may a maintainer manually release the three checked files
against the same remote tag and commit. Any change requires another sign-off.
.EXAMPLE
./tools/test-windows-release.ps1 -OutputDir dist/windows -Tag v0.5.0 -Commit $revision -SetupSha256 $acceptedExe -PortableSha256 $acceptedZip -Approve
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$OutputDir,
    [Parameter(Mandatory)][ValidatePattern('\Av[0-9]+\.[0-9]+\.[0-9]+\z')][string]$Tag,
    [Parameter(Mandatory)][ValidatePattern('\A[0-9a-f]{40}\z')][string]$Commit,
    [Parameter(Mandatory)][ValidatePattern('\A[0-9a-f]{64}\z')][string]$SetupSha256,
    [Parameter(Mandatory)][ValidatePattern('\A[0-9a-f]{64}\z')][string]$PortableSha256,
    [switch]$Approve
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (!$Approve) { throw 'Explicit acceptance of the signed build is required (-Approve)' }
$root = (Resolve-Path -LiteralPath "$PSScriptRoot/..").Path
$spec = Get-Content -Raw -LiteralPath "$root/app_flutter/pubspec.yaml"
if ($spec -cnotmatch '(?m)^version:\s*([0-9]+\.[0-9]+\.[0-9]+)\+[0-9]+\s*$' -or $Tag -cne "v$($Matches[1])") {
    throw 'Release tag does not match the application version'
}
foreach ($ref in 'HEAD', "refs/tags/$Tag") {
    $resolved = git -C $root rev-parse --verify "$ref^{commit}"
    if ($LASTEXITCODE -or $resolved -ne $Commit) { throw "Unexpected release commit for $ref" }
}
$changes = git -C $root status --porcelain --untracked-files=normal
if ($LASTEXITCODE -or $changes) { throw 'Release checkout must be clean' }
& python -B "$root/tools/check_gnb_source.py" --tracked --distribution
if ($LASTEXITCODE) { throw 'Source isolation or GNB distribution approval failed' }

$setup = "YQdesk-Setup-$($Tag.Substring(1))-x64.exe"
$zip = 'YQdesk-windows-x64.zip'
$expected = @($setup, $zip, 'SHA256SUMS.txt')
$assets = @(Get-ChildItem -LiteralPath $OutputDir -Force)
if ($assets.Count -ne $expected.Count) { throw 'Expected exactly three Windows release files' }
foreach ($file in $assets) {
    if ($file.Name -cnotin $expected -or $file.PSIsContainer -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Unexpected release file $($file.Name)"
    }
}
$installer = Join-Path $OutputDir $setup
if ((Get-FileHash -LiteralPath $installer -Algorithm SHA256).Hash -ne $SetupSha256 -or
    (Get-FileHash -LiteralPath (Join-Path $OutputDir $zip) -Algorithm SHA256).Hash -ne $PortableSha256) {
    throw 'Files differ from the accepted signed build'
}

# test-package binds the ZIP entries to these exact Release binaries, checks
# versions, GNB pins, both checksums and the installer without executing it.
& "$root/packaging/windows/test-package.ps1" -OutputDir $OutputDir -IncludeGnb
$signer = $env:YQDESK_WINDOWS_SIGNER_SHA256
if ($signer -notmatch '\A[0-9a-f]{64}\z') { throw 'Missing approved Windows signing certificate SHA-256' }
foreach ($path in @(
    $installer
    "$root/app_flutter/build/windows/x64/runner/Release/yqdesk_flutter.exe"
    "$root/target/release/yq-service.exe"
    "$root/target/release/yq-cli.exe"
    "$root/target/release/yq_ffi.dll"
)) {
    $signature = Get-AuthenticodeSignature -LiteralPath $path
    if ($signature.Status -ne 'Valid' -or $signature.SignatureType -ne 'Authenticode' -or
        !$signature.SignerCertificate -or $signature.SignerCertificate.GetCertHashString('SHA256') -ne $signer) {
        throw "Missing or unapproved Authenticode signature on $path"
    }
}
Write-Output "Windows release verified for manual publication: $Tag $Commit"
Write-Output "$SetupSha256  $setup"
Write-Output "$PortableSha256  $zip"
