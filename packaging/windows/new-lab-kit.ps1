#Requires -Version 7.0
<#
Assemble a Windows lab kit from two trusted, locally verified builds.
No installer, client or test in the kit is executed. Only the named inputs
are included. A new ZIP is published after every entry has been read back.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$OutputDir,
    [Parameter(Mandatory)][string]$PreviousDir,
    [Parameter(Mandatory)][string]$Destination
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'test-package-common.ps1')

$target = [IO.Path]::GetFullPath($Destination, $PWD.Path)
if ([IO.Path]::GetExtension($target) -ine '.zip') { throw 'Destination must be a new .zip file.' }
if (Test-Path -LiteralPath $target) { throw "Destination already exists: $target" }
$repository = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../..')).Path
$inputs = [ordered]@{}

function Add-LabInput([string]$Entry, [string]$Source) {
    $file = Get-Item -LiteralPath $Source -Force
    if ($file -isnot [IO.FileInfo] -or !$file.Length -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Expected a non-empty regular file for $Entry"
    }
    $inputs.Add($Entry, @{
        Path = $file.FullName
        Hash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash
    })
}

function Add-LabBuild([string]$Folder, [string]$Directory) {
    $package = Read-LabPackage $Directory -Previous:($Folder -ceq 'previous')
    $installer = [IO.Path]::GetFileName($package.Installer)
    foreach ($name in $package.Files.Keys) {
        if ($name -match '\.(key|pem|pfx|p12|private|env|db|sqlite|bak|log|map)$' -or
            ($name -like '*.json' -and $name -notin 'native_assets.json',
                'data/flutter_assets/FontManifest.json','data/flutter_assets/NativeAssetsManifest.json')) {
            throw "Unexpected private or runtime file in the $Folder portable package."
        }
    }

    $portable = 'YQdesk-windows-x64.zip'
    # Only the package object belongs on this function's success stream.
    $verify = @('--windows', (Join-Path $Directory $portable), '--setup', $package.Installer)
    $baseline = Get-LabGnbBaseline $package.Build -Previous:($Folder -ceq 'previous')
    if ($baseline) { $verify += "--upgrade-from-$baseline" }
    & python -B (Join-Path $repository 'tools/check_gnb_source.py') @verify | Out-Host
    if ($LASTEXITCODE) { throw "Source isolation check failed for the $Folder lab build" }
    $sums = Join-Path $Directory 'SHA256SUMS.txt'
    Add-LabInput "$Folder/$installer" $package.Installer
    Add-LabInput "$Folder/$portable" (Join-Path $Directory $portable)
    Add-LabInput "$Folder/SHA256SUMS.txt" $sums
    # No extra lines, paths or personal metadata in the copied checksum list.
    $lines = @(Get-Content -LiteralPath $sums)
    if ($lines.Count -ne 2 -or $inputs["$Folder/$installer"].Hash -ine $package.Hash) {
        throw "Unexpected checksums in $Folder"
    }
    foreach ($leaf in $installer, $portable) {
        $expected = $inputs["$Folder/$leaf"].Hash + '  ' + $leaf
        if ($expected -notin $lines) { throw "Checksum mismatch for $Folder/$leaf" }
    }
    return $package
}

$current = Add-LabBuild 'current' $OutputDir
$previous = Add-LabBuild 'previous' $PreviousDir
Assert-UpgradePair $previous $current
Write-Host "Lab upgrade: $($previous.Build) to $($current.Build)"
foreach ($name in @(
    'tools/test-gnb-pair.ps1',
    'tools/test-gnb-pair-macos.py',
    'tools/compare-gnb-pair.ps1',
    'packaging/windows/gnb-win64.json',
    'packaging/windows/gnb-win64-0.5.0-17.json',
    'packaging/windows/gnb-win64-0.5.0-18-23.json',
    'packaging/windows/test-package-common.ps1',
    'packaging/windows/test-lifecycle.ps1',
    'packaging/windows/test-admin-lifecycle.ps1',
    'packaging/windows/test-wintun.ps1',
    'packaging/windows/test-upgrade-evidence.ps1',
    'docs/review-0.5/gnb-pair.zh-CN.md'
)) {
    Add-LabInput $name (Join-Path $repository $name)
}
Add-LabInput 'README.zh-CN.md' (Join-Path $repository 'docs/review-0.5/phase4-lab.zh-CN.md')

$parent = [IO.Path]::GetDirectoryName($target)
[void][IO.Directory]::CreateDirectory($parent)
$staging = Join-Path $parent ('.yqdesk-lab-' + [guid]::NewGuid().ToString('N') + '.tmp')
$archive = [IO.Compression.ZipFile]::Open($staging, 'Create')
try {
    try {
        foreach ($name in $inputs.Keys) {
            $level = if ($name -match '\.(zip|exe)$') { 'NoCompression' } else { 'Optimal' }
            [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
                $archive, $inputs[$name].Path, $name, [IO.Compression.CompressionLevel]$level)
        }
    } finally { $archive.Dispose() }

    $archive = [IO.Compression.ZipFile]::OpenRead($staging)
    try {
        if ($archive.Entries.Count -ne $inputs.Count) { throw 'Unexpected lab kit entry count.' }
        foreach ($name in $inputs.Keys) {
            $entry = $archive.GetEntry($name)
            if (!$entry) { throw "Missing lab kit entry: $name" }
            $stream = $entry.Open()
            try { $actual = (Get-FileHash -InputStream $stream -Algorithm SHA256).Hash }
            finally { $stream.Dispose() }
            $source = $inputs[$name]
            if ($actual -cne $source.Hash -or
                $actual -cne (Get-FileHash -LiteralPath $source.Path -Algorithm SHA256).Hash) {
                throw "Lab kit entry or input changed during packaging: $name"
            }
        }
    } finally { $archive.Dispose() }

    $digest = (Get-FileHash -LiteralPath $staging -Algorithm SHA256).Hash
    # Same-directory rename with no overwrite, including a concurrent publisher.
    [IO.File]::Move($staging, $target, $false)
    Write-Host "Verified $($inputs.Count) lab kit entries. SHA-256:"
    Write-Output ('{0}  {1}' -f $digest.ToLowerInvariant(), [IO.Path]::GetFileName($target))
} finally {
    if (Test-Path -LiteralPath $staging) { Remove-Item -LiteralPath $staging -Force }
}
