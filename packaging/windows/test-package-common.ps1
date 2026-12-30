#Requires -Version 7.0
# Verify trusted local packages before exercising either installation scope.
function Get-PortableBuild($Entry) {
    # Older installers lack the build number. Read the verified portable
    # runner's PE version as data, never execute it or use the ZIP entry path.
    $temp = [IO.Path]::GetTempFileName()
    try {
        [IO.Compression.ZipFileExtensions]::ExtractToFile($Entry, $temp, $true)
        $info = [Diagnostics.FileVersionInfo]::GetVersionInfo($temp)
        $build = $info.ProductVersion
        if ($info.ProductName -cne 'YQdesk' -or $build -cnotmatch '\A[0-9]+\.[0-9]+\.[0-9]+\+[0-9]+\z' -or
            $info.FileVersionRaw.ToString() -cne $build.Replace('+','.') -or
            $info.ProductVersionRaw.ToString() -cne $build.Replace('+','.')) {
            throw 'Invalid portable YQdesk build'
        }
        return $build
    } finally { Remove-Item -LiteralPath $temp -Force }
}

function Assert-UpgradePair($Previous, $Current) {
    if ($Current.Version -cne $Current.Build) { throw 'Current installer must register its full build number' }
    if ($Current.Hash -ceq $Previous.Hash -or
        [version]$Current.Build.Replace('+','.') -le [version]$Previous.Build.Replace('+','.')) {
        throw 'Expected a strictly newer YQdesk build for upgrade testing'
    }
}

function Test-DowngradeGuard($Previous) {
    # Only installers from +6 onward reject a newer build before stopping
    # the tray/service. Never launch a legacy setup in reverse order.
    return $Previous.Version -ceq $Previous.Build -and
        [version]$Previous.Build.Replace('+','.') -ge [version]'0.5.0.6'
}

function Assert-DowngradeBlocked([int]$Code, [string]$Log, $Previous, $Current) {
    $expected = "YQdesk version check blocked installation: A newer YQdesk build ($($Current.Build.Replace('+','.'))) is installed. " +
        "Use that build or a later installer instead of $($Previous.Build)."
    if (!$Code -or !(Select-String -LiteralPath $Log -Pattern ([regex]::Escape($expected) + '\s*$') -CaseSensitive -Quiet)) {
        throw "Missing downgrade rejection (exit $Code). See $Log"
    }
}

function Assert-SetupAction([string]$Log, $Previous, $Current, [switch]$Repair) {
    $expected = if ($Repair) {
        "YQdesk repair $($Current.Build)"
    } else {
        "YQdesk upgrade $($Previous.Build.Replace('+','.')) to $($Current.Build)"
    }
    if (!(Select-String -LiteralPath $Log -Pattern ([regex]::Escape($expected) + '\s*$') -CaseSensitive -Quiet)) {
        throw "Missing installer decision '$expected' in $Log"
    }
}

function Read-LocalPackage([string]$Dir) {
    $files = @(Get-ChildItem -LiteralPath $Dir -Filter 'YQdesk-Setup-*-x64.exe' -File)
    if ($files.Count -ne 1) { throw "Expected one installer under $Dir" }
    $setup = $files[0]
    $zip = Get-Item -LiteralPath (Join-Path $Dir 'YQdesk-windows-x64.zip')
    $sums = @(Get-Content -LiteralPath (Join-Path $Dir 'SHA256SUMS.txt'))
    if ($sums.Count -ne 2) { throw "Unexpected checksum list for $Dir" }
    $installerHash = $null
    $portableHash = $null
    foreach ($file in $setup, $zip) {
        $hash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash
        if ($file -eq $setup) { $installerHash = $hash } else { $portableHash = $hash }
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
        $runner = $archive.GetEntry('yqdesk_flutter.exe')
        if (!$runner) { throw 'Missing desktop client' }
        $build = Get-PortableBuild $runner
    } finally { $archive.Dispose() }
    $release = $build.Split('+')[0]
    $info = $setup.VersionInfo
    $version = $info.ProductVersion.Trim()
    # Starting with 0.5.0+6 every installer has a full version. Do not
    # accept an older three-part installer paired with a newer portable ZIP.
    $legacy = $version -ceq $release -and [version]$build.Replace('+','.') -lt [version]'0.5.0.6'
    $raw = if ($legacy) { "$release.0" } else { $build.Replace('+','.') }
    if ((!$legacy -and $version -cne $build) -or $setup.Name -cne "YQdesk-Setup-$release-x64.exe" -or
        $info.FileVersion.Trim() -cne $version -or $info.FileVersionRaw.ToString() -cne $raw -or
        $info.ProductVersionRaw.ToString() -cne $raw) {
        throw "Installer and portable build mismatch for $Dir"
    }
    return @{ Installer=$setup.FullName; Version=$version; Build=$build; Files=$manifest
        Hash=$installerHash; PortableHash=$portableHash }
}
function Assert-InstalledPayload($Package, [string]$Dir) {
    foreach ($name in $Package.Files.Keys) {
        $path = Join-Path $Dir $name
        if ((Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -cne $Package.Files[$name]) {
            throw "Installed content mismatch for $name"
        }
    }
}
