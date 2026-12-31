#Requires -Version 7.0
# Verify a package without extracting or running any bundled program.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$OutputDir,
    [string]$RustReleaseDir = (Join-Path $PSScriptRoot '../../target/release'),
    [string]$FlutterReleaseDir = (Join-Path $PSScriptRoot '../../app_flutter/build/windows/x64/runner/Release'),
    [switch]$IncludeGnb = $true
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$pubspec = Get-Content -Raw -LiteralPath (Join-Path $PSScriptRoot '../../app_flutter/pubspec.yaml')
if ($pubspec -notmatch '(?m)^version:\s*(([0-9]+\.[0-9]+\.[0-9]+)\+[0-9]+)\s*$') { throw 'Missing build version' }
$build = $Matches[1]
$version = $Matches[2]
$setup = Get-Item -LiteralPath (Join-Path $OutputDir "YQdesk-Setup-$version-x64.exe")
$zip = Get-Item -LiteralPath (Join-Path $OutputDir 'YQdesk-windows-x64.zip')
foreach ($file in $setup, (Get-Item -LiteralPath (Join-Path $FlutterReleaseDir 'yqdesk_flutter.exe'))) {
    $info = $file.VersionInfo
    if ($info.ProductVersion.Trim() -cne $build -or $info.FileVersion.Trim() -cne $build -or
        $info.FileVersionRaw.ToString() -cne $build.Replace('+','.') -or
        $info.ProductVersionRaw.ToString() -cne $build.Replace('+','.')) {
        throw "Expected YQdesk $build in $($file.Name)"
    }
    & (Join-Path $PSScriptRoot 'test-brand-icon.ps1') -ExePath $file.FullName
}
$sums = @(Get-Content -LiteralPath (Join-Path $OutputDir 'SHA256SUMS.txt'))
if ($sums.Count -ne 2) { throw 'Expected checksums for the installer and portable package' }
foreach ($file in $zip, $setup) {
    $digest = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash
    if ("$digest  $($file.Name)" -notin $sums) { throw "Checksum mismatch: $($file.Name)" }
}

& python -B (Join-Path $PSScriptRoot '../../tools/check_gnb_source.py') --windows $zip.FullName --setup $setup.FullName
if ($LASTEXITCODE) { throw 'Package failed source isolation checks' }
$archive = [IO.Compression.ZipFile]::OpenRead($zip.FullName)
try {
    $mustShip = @(
        'yqdesk_flutter.exe', 'flutter_windows.dll', 'native_assets.json',
        'msvcp140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll',
        'data/app.so', 'data/icudtl.dat', 'data/flutter_assets/AssetManifest.bin',
        'data/flutter_assets/NOTICES.Z',
        'LICENSE', 'QUICK_START.zh-CN.md', 'THIRD_PARTY_NOTICES.md', 'RUST_DEPENDENCIES.tsv', 'RUST_LICENSES.txt'
    )
    $lock = Get-Content -Raw -LiteralPath (Join-Path $PSScriptRoot 'gnb-win64.json') | ConvertFrom-Json -AsHashtable
    $gnbFiles = @{}
    if ($IncludeGnb) {
        foreach ($name in $lock.files.Keys) { $gnbFiles["gnb/$name"] = $lock.files[$name] }
        $mustShip += $gnbFiles.Keys
    }
    foreach ($name in $mustShip) {
        $entry = $archive.GetEntry($name)
        if (!$entry -or !$entry.Length) { throw "Required asset absent or empty: $name" }
    }
    $seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($entry in $archive.Entries) {
        $name = $entry.FullName
        if ($name -match '(^/|:|\\|(^|/)\.\./|\.(pdb|log|key|pem|env|db|sqlite|bak)$)' -or
            !$seen.Add($name) -or
            ($name -like 'gnb/*' -and !$gnbFiles.ContainsKey($name)) -or
            ($name.EndsWith('.json') -and $name -notin 'native_assets.json', 'data/flutter_assets/FontManifest.json', 'data/flutter_assets/NativeAssetsManifest.json')) {
            throw "Unexpected file in the portable package: $name"
        }
    }
    foreach ($name in $gnbFiles.Keys) {
        $stream = $archive.GetEntry($name).Open()
        try {
            $actual = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($stream))
            if ($actual -cne $gnbFiles[$name]) { throw "GNB package content mismatch: $name" }
        } finally { $stream.Dispose() }
    }
    $native = 'yq_ffi.dll', 'yq-service.exe', 'yq-cli.exe'
    $brand = 'yqdesk_icon.png', 'yqdesk_icon_dark.png', 'yqdesk_logo.png', 'yqdesk_logo_dark.png' |
        ForEach-Object { "data/flutter_assets/assets/brand/$_" }
    foreach ($name in ($native + $brand + @('data/app.so', 'yqdesk_flutter.exe', 'flutter_windows.dll'))) {
        $source = if ($name -in $brand) {
            Join-Path $PSScriptRoot "../../app_flutter/assets/brand/$(Split-Path $name -Leaf)"
        } elseif ($name -in $native) {
            Join-Path $RustReleaseDir $name
        } else {
            Join-Path $FlutterReleaseDir $name
        }
        $expected = (Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash
        $entry = $archive.GetEntry($name)
        if (!$entry -or !$entry.Length) { throw "Required component absent or empty: $name" }
        $data = $entry.Open()
        $hasher = [Security.Cryptography.SHA256]::Create()
        try {
            $actual = [BitConverter]::ToString($hasher.ComputeHash($data)).Replace('-', '')
            if ($actual -ne $expected) { throw "Stale or invalid component: $name" }
        } finally {
            $hasher.Dispose()
            $data.Dispose()
        }
    }
    foreach ($name in 'RUST_DEPENDENCIES.tsv', 'RUST_LICENSES.txt', 'native_assets.json', 'data/flutter_assets/NativeAssetsManifest.json') {
        $reader = [IO.StreamReader]::new($archive.GetEntry($name).Open())
        try {
            $contents = $reader.ReadToEnd()
            if ($contents -match '(?i)[a-z]:\\(Users|Windows)\\|\.cargo[\\/]registry[\\/]' -or
                $contents.Contains((Resolve-Path -LiteralPath "$PSScriptRoot/../..").Path)) {
                throw "Local build path present in $name"
            }
            if ($name -eq 'RUST_DEPENDENCIES.tsv') {
                $inventory = @($contents | ConvertFrom-Csv -Delimiter "`t")
                if (!$inventory.Count) { throw 'Rust dependency inventory is empty' }
            } elseif ($name -eq 'RUST_LICENSES.txt') {
                foreach ($crate in $inventory) {
                    $identity = "$($crate.Crate) $($crate.Version)"
                    if (!$contents.Contains("===== $identity ($($crate.'Declared license')) =====")) {
                        throw "Missing license section for $identity"
                    }
                }
            }
        } finally {
            $reader.Dispose()
        }
    }
    Write-Host "Verified YQdesk $build installer and runner versions, checksums and $($archive.Entries.Count) portable package entries."
} finally {
    $archive.Dispose()
}
