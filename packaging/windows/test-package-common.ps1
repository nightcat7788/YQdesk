#Requires -Version 7.0
# Verify trusted local packages before exercising either installation scope.
function Read-LocalPackage([string]$Dir) {
    $files = @(Get-ChildItem -LiteralPath $Dir -Filter 'YQdesk-Setup-*-x64.exe' -File)
    if ($files.Count -ne 1) { throw "Expected one installer under $Dir" }
    $setup = $files[0]
    $zip = Get-Item -LiteralPath (Join-Path $Dir 'YQdesk-windows-x64.zip')
    $sums = @(Get-Content -LiteralPath (Join-Path $Dir 'SHA256SUMS.txt'))
    $installerHash = $null
    foreach ($file in $setup, $zip) {
        $hash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash
        if ($file -eq $setup) { $installerHash = $hash }
        if ("$hash  $($file.Name)" -notin $sums) { throw "Checksum mismatch for $($file.Name)" }
    }
    $archive = [IO.Compression.ZipFile]::OpenRead($zip.FullName)
    $manifest = @{}
    try {
        foreach ($entry in $archive.Entries) {
            $name = $entry.FullName
            if ($name -match '(^/|:|\\|(^|/)\.{0,2}(/|$))' -or $manifest.ContainsKey($name)) { throw "Invalid entry $name" }
            $stream = $entry.Open()
            try { $manifest[$name] = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($stream)) }
            finally { $stream.Dispose() }
        }
    } finally { $archive.Dispose() }
    if (!$manifest.ContainsKey('yqdesk_flutter.exe')) { throw 'Missing desktop client' }
    return @{ Installer=$setup.FullName; Version=$setup.VersionInfo.ProductVersion.Trim(); Files=$manifest; Hash=$installerHash }
}
function Assert-InstalledPayload($Package, [string]$Dir) {
    foreach ($name in $Package.Files.Keys) {
        $path = Join-Path $Dir $name
        if ((Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -cne $Package.Files[$name]) {
            throw "Installed content mismatch for $name"
        }
    }
}
