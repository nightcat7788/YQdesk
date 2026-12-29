#Requires -Version 7.0
<#
Prepare or verify the nine pinned x64 package inputs without executing them.
  Local publisher: -SourceArchive <original source zip> -BinaryDirectory <four EXEs> -ExportBundle <new zip>
  Clean CI: -BundlePath <exported zip> or -BundleUrl <HTTPS location of that zip>
  Offline: -VerifyOnly [-OutputDirectory <assembled gnb directory>]

The original developer archive contains private runtime configuration.
Never publish that archive or copy it to CI. Only export the filtered bundle.
Existing mismatched files are never replaced. Use a separate OutputDirectory
when preparing a different build.
#>
[CmdletBinding(DefaultParameterSetName = 'Local')]
param(
    [Parameter(ParameterSetName = 'Local')][string]$SourceArchive,
    [Parameter(ParameterSetName = 'Local')][string]$BinaryDirectory,
    [Parameter(ParameterSetName = 'Local')][string]$CacheDirectory,
    [Parameter(Mandatory, ParameterSetName = 'Bundle')][string]$BundlePath,
    [Parameter(Mandatory, ParameterSetName = 'Download')][uri]$BundleUrl,
    [Parameter(Mandatory, ParameterSetName = 'Verify')][switch]$VerifyOnly,
    [string]$OutputDirectory = (Join-Path $PSScriptRoot '../../vendor/gnb-win64'),
    [string]$ExportBundle
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$lock = Get-Content -Raw -LiteralPath (Join-Path $PSScriptRoot 'gnb-win64.json') | ConvertFrom-Json -AsHashtable
$files = $lock.files
$OutputDirectory = [IO.Path]::GetFullPath($OutputDirectory, $PWD.Path)
if (!$BinaryDirectory) { $BinaryDirectory = $OutputDirectory }
if (!$CacheDirectory) { $CacheDirectory = Join-Path $OutputDirectory '.sources' }

function Assert-GnbFile([string]$Path, [string]$Sha256) {
    if (!(Test-Path -LiteralPath $Path -PathType Leaf)) { throw "Missing GNB material: $Path" }
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash -cne $Sha256) {
        throw "GNB material SHA-256 mismatch: $Path (nothing will replace this file)"
    }
}

function Get-GnbDownload([uri]$Uri, [string]$Destination) {
    if (!$Uri.IsAbsoluteUri -or $Uri.Scheme -ne 'https') { throw 'Expected an HTTPS material URL.' }
    try {
        Invoke-WebRequest -Uri $Uri -OutFile $Destination -TimeoutSec 120 -MaximumRetryCount 2
    } catch {
        # Bundle URLs may carry temporary access tokens.
        throw "Could not download GNB materials from $($Uri.Host)."
    }
}

function Copy-GnbZipEntry($Zip, [string]$Name, [string]$Destination) {
    $entry = $Zip.GetEntry($Name)
    if (!$entry -or $entry.Length -lt 1 -or $entry.Length -gt 16MB) { throw "Missing or invalid ZIP entry: $Name" }
    [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $Destination)
}

function Add-GnbZipFile($Zip, [string]$Name, [IO.Stream]$Source) {
    $entry = $Zip.CreateEntry($Name, [IO.Compression.CompressionLevel]::NoCompression)
    $entry.LastWriteTime = [DateTimeOffset]::new(2026, 12, 25, 0, 0, 0, [TimeSpan]::Zero)
    $entry.ExternalAttributes = 0
    $stream = $entry.Open()
    try { $Source.CopyTo($stream) } finally { $stream.Dispose() }
}

function New-GnbSourceZip([string]$InputZip, [string]$License, [string]$OutputZip) {
    # The original archive includes sample identities, private keys, and editor
    # state. Only the pinned Windows build inputs may leave the local machine.
    $inputArchive = [IO.Compression.ZipFile]::OpenRead($InputZip)
    try {
        $entries = $inputArchive.Entries | Where-Object {
            $_.FullName -cmatch '^gnb/(version|Makefile[.](inc|mingw_x86_64)|(src|libs)/[A-Za-z0-9_./-]+([.](c|h|rc|manifest|md|txt)|/(README|VERSION|LICENSE)))$'
        }
        $zip = [IO.Compression.ZipFile]::Open($OutputZip, 'Create')
        try {
            foreach ($entry in $entries) {
                $stream = $entry.Open()
                try { Add-GnbZipFile $zip $entry.FullName $stream } finally { $stream.Dispose() }
            }
            $stream = [IO.File]::OpenRead($License)
            try { Add-GnbZipFile $zip 'gnb/LICENSE' $stream } finally { $stream.Dispose() }
        } finally { $zip.Dispose() }
    } finally { $inputArchive.Dispose() }
}

function New-GnbLocalFiles([string]$Stage) {
    if (!$SourceArchive) {
        throw 'An empty cache needs -BundlePath or -BundleUrl. For local preparation use -SourceArchive and -BinaryDirectory.'
    }
    $original = (Resolve-Path -LiteralPath $SourceArchive).Path
    Assert-GnbFile $original $lock.opengnb.sourceSha256
    foreach ($name in $files.Keys | Where-Object { $_ -like '*.exe' }) {
        Copy-Item -LiteralPath (Join-Path $BinaryDirectory $name) -Destination $Stage
    }

    $license = Join-Path $Stage 'LICENSE.txt'
    $wintun = Join-Path $Stage 'wintun-0.14.1.zip'
    foreach ($item in @(
        @{ name = 'gpl-3.0.txt'; dest = $license; url = $lock.opengnb.licenseUrl; hash = $files['LICENSE.txt'] }
        @{ name = 'wintun-0.14.1.zip'; dest = $wintun; url = $lock.wintun.url; hash = $lock.wintun.sha256 }
    )) {
        $cache = Join-Path $CacheDirectory $item.name
        if (Test-Path -LiteralPath $cache) {
            Copy-Item -LiteralPath $cache -Destination $item.dest
        } else {
            Get-GnbDownload $item.url $item.dest
        }
        Assert-GnbFile $item.dest $item.hash
    }
    $zip = [IO.Compression.ZipFile]::OpenRead($wintun)
    try {
        Copy-GnbZipEntry $zip 'wintun/LICENSE.txt' (Join-Path $Stage 'WINTUN-LICENSE.txt')
        Copy-GnbZipEntry $zip 'wintun/bin/amd64/wintun.dll' (Join-Path $Stage 'wintun.dll')
    } finally { $zip.Dispose() }
    New-GnbSourceZip $original $license (Join-Path $Stage 'opengnb-source.zip')
    $notice = @'
YQdesk Windows component notes

OpenGNB Dev 1.7.0 (protocol 1.7.0)
Copyright (C) 2019 gnbdev
Project: https://github.com/opengnb/opengnb
The four Windows executables are project-supplied development binaries.
No upstream Windows release or byte-for-byte rebuild is claimed.
The project-supplied 2026-12-25 source snapshot declares GPL-3.0-or-later
in src/gnb_version.h. See LICENSE.txt for the full GPL version 3 text.

opengnb-source.zip includes the unmodified Windows build inputs, bundled
library sources and notices under gnb/libs, and a copy of the GPL.
It excludes runtime configurations, identities, and editor metadata.
From the extracted gnb directory on a Linux host with GNU Make and
MinGW-w64 for x86_64, the included build recipe is:
  make -f Makefile.mingw_x86_64 CC=x86_64-w64-mingw32-gcc WINDRES=x86_64-w64-mingw32-windres
The source archive does not include the separately distributed driver.

Wintun 0.14.1 for AMD64
Copyright (C) 2018-2021 WireGuard LLC. All Rights Reserved.
https://www.wintun.net/builds/wintun-0.14.1.zip
The unmodified signed wintun.dll is provided under the Prebuilt Binaries
License in WINTUN-LICENSE.txt, copied directly from the official archive.
'@
    [IO.File]::WriteAllText((Join-Path $Stage 'NOTICE.txt'), $notice.Replace("`r`n", "`n") + "`n", [Text.UTF8Encoding]::new($false))
}

# First check every existing material, including on partial-cache recovery.
$missing = @()
foreach ($name in $files.Keys) {
    $file = Join-Path $OutputDirectory $name
    if ($VerifyOnly -or (Test-Path -LiteralPath $file)) { Assert-GnbFile $file $files[$name] }
    else { $missing += $name }
}

if ($missing.Count -or $BundlePath -or $BundleUrl -or $SourceArchive) {
    $stage = Join-Path ([IO.Path]::GetTempPath()) ("yqdesk-gnb-" + [guid]::NewGuid())
    [void][IO.Directory]::CreateDirectory($stage)
    try {
        if ($BundleUrl) {
            $BundlePath = Join-Path $stage 'bundle.zip'
            Get-GnbDownload $BundleUrl $BundlePath
        }
        if ($BundlePath) {
            $zip = [IO.Compression.ZipFile]::OpenRead((Resolve-Path -LiteralPath $BundlePath).Path)
            try {
                if ($zip.Entries.Count -ne $files.Count) { throw 'Expected only the nine pinned GNB files in the bundle.' }
                foreach ($name in $files.Keys) {
                    Copy-GnbZipEntry $zip $name (Join-Path $stage $name)
                }
            } finally { $zip.Dispose() }
        } else {
            New-GnbLocalFiles $stage
        }
        foreach ($name in $files.Keys) { Assert-GnbFile (Join-Path $stage $name) $files[$name] }
        [void][IO.Directory]::CreateDirectory($OutputDirectory)
        foreach ($name in $missing) {
            [IO.File]::Copy((Join-Path $stage $name), (Join-Path $OutputDirectory $name), $false)
        }
    } finally {
        $resolved = (Resolve-Path -LiteralPath $stage).Path
        if ($resolved -eq $stage -and (Split-Path $resolved -Parent) -eq ([IO.Path]::GetTempPath()).TrimEnd('\','/')) {
            Remove-Item -LiteralPath $resolved -Recurse -Force
        }
    }
}

if ($ExportBundle) {
    $destination = [IO.Path]::GetFullPath($ExportBundle, $PWD.Path)
    $zip = [IO.Compression.ZipFile]::Open($destination, 'Create')
    try {
        foreach ($name in $files.Keys | Sort-Object -CaseSensitive) {
            $stream = [IO.File]::OpenRead((Join-Path $OutputDirectory $name))
            try { Add-GnbZipFile $zip $name $stream } finally { $stream.Dispose() }
        }
    } finally { $zip.Dispose() }
    Write-Host "Bundle SHA-256: $((Get-FileHash -Algorithm SHA256 -LiteralPath $destination).Hash)"
}
Write-Host "Verified $($files.Count) files for OpenGNB $($lock.opengnb.version) and Wintun $($lock.wintun.version) amd64."
