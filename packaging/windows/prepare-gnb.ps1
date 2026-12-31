#Requires -Version 7.0
<#
Prepare or verify the pinned x64 runtime. Never provide engine source to this tool.
  Local: -BinaryDirectory <four EXEs> [-CacheDirectory <GPL and Wintun>] [-ExportBundle <new zip>]
  Clean CI: -BundlePath <runtime zip> or -BundleUrl <HTTPS location>
  Offline: -VerifyOnly [-OutputDirectory <runtime directory>]
Existing mismatched files are never replaced. Use a separate OutputDirectory
when preparing a different build.
#>
[CmdletBinding(DefaultParameterSetName = 'Local')]
param(
    [Parameter(ParameterSetName = 'Local')][string]$BinaryDirectory,
    [Parameter(ParameterSetName = 'Local')][string]$CacheDirectory,
    [Parameter(Mandatory, ParameterSetName = 'Bundle')][string]$BundlePath,
    [Parameter(Mandatory, ParameterSetName = 'Download')][uri]$BundleUrl,
    [Parameter(Mandatory, ParameterSetName = 'Verify')][switch]$VerifyOnly,
    [string]$OutputDirectory = (Join-Path $PSScriptRoot '../../vendor/gnb-win64-1.7.0-winthreads'),
    [string]$ExportBundle
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$lock = Get-Content -Raw -LiteralPath (Join-Path $PSScriptRoot 'gnb-win64.json') | ConvertFrom-Json -AsHashtable
$files = $lock.files
# A lockfile update may change a digest but may never introduce another file.
$runtime = 'gnb.exe','gnb_ctl.exe','gnb_crypto.exe','gnb_es.exe','wintun.dll','LICENSE.txt','WINTUN-LICENSE.txt','NOTICE.txt'
if ($files.Count -ne $runtime.Count -or @($runtime | Where-Object { $_ -cnotin $files.Keys }).Count) {
    throw 'Invalid GNB runtime allowlist'
}
$OutputDirectory = [IO.Path]::GetFullPath($OutputDirectory, $PWD.Path)
if (Test-Path -LiteralPath $OutputDirectory) {
    foreach ($item in Get-ChildItem -LiteralPath $OutputDirectory -Force) {
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Linked runtime material' }
        if ($item.PSIsContainer -and $item.Name -ceq '.sources') { continue }
        if ($item.PSIsContainer -or $item.Name -cnotin $runtime) {
            throw "Unexpected GNB runtime material: $($item.Name). Isolate legacy caches before building."
        }
    }
}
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

function New-GnbLocalFiles([string]$Stage) {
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
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'notices/OpenGNB.txt') -Destination (Join-Path $Stage 'NOTICE.txt')
}

# First check every existing material, including on partial-cache recovery.
$missing = @()
foreach ($name in $files.Keys) {
    $file = Join-Path $OutputDirectory $name
    if ($VerifyOnly -or (Test-Path -LiteralPath $file)) { Assert-GnbFile $file $files[$name] }
    else { $missing += $name }
}

if ($missing.Count -or $BundlePath -or $BundleUrl) {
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
                if ($zip.Entries.Count -ne $files.Count) { throw 'Expected only the eight pinned runtime files. Legacy source bundles are forbidden.' }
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
