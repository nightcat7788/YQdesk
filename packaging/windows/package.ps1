#Requires -Version 7.0
<#
Build Windows deliverables from existing Flutter and Rust release builds.
The output directory must be new. Only the fresh installer's extraction-only
self-check runs. It exits before installation and never starts a bundled program.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$OutputDir,
    [string]$Version,
    [string]$IsccPath,
    [string]$FlutterReleaseDir,
    [string]$RustReleaseDir,
    [string]$CrtDir,
    [switch]$IncludeGnb = $true,
    [switch]$ForDistribution
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../..')).Path
$guard = Join-Path $root 'tools/check_gnb_source.py'
if ($IncludeGnb -and ($ForDistribution -or $env:GITHUB_ACTIONS -eq 'true')) {
    & python -B $guard --distribution
    if ($LASTEXITCODE) { throw 'GNB distribution approval missing or stale' }
}
if ($IncludeGnb) { & (Join-Path $PSScriptRoot 'prepare-gnb.ps1') -VerifyOnly }
if (!$FlutterReleaseDir) { $FlutterReleaseDir = Join-Path $root 'app_flutter/build/windows/x64/runner/Release' }
if (!$RustReleaseDir) { $RustReleaseDir = Join-Path $root 'target/release' }
$output = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDir)
if (Test-Path -LiteralPath $output) { throw "Output already exists, choose a new directory: $output" }

$pubspec = Get-Content -Raw -LiteralPath (Join-Path $root 'app_flutter/pubspec.yaml')
if ($pubspec -notmatch '(?m)^version:\s*(([0-9]+\.[0-9]+\.[0-9]+)\+([0-9]+))\s*$') { throw 'Invalid Flutter build version' }
$build = $Matches[1]
$expected = $Matches[2]
$buildNumber = $Matches[3]
$windowsVersion = "$expected.$buildNumber"
foreach ($component in $windowsVersion.Split('.')) {
    if ($component -notmatch '^(0|[1-9][0-9]{0,4})$' -or [int]$component -gt 65535) {
        throw "Invalid Windows version component in Flutter $build"
    }
}
if ($PSBoundParameters.ContainsKey('Version') -and $Version -cnotin @($expected, "v$expected")) {
    throw "Requested version '$Version' does not match Flutter $build"
}
$Version = $expected
foreach ($crate in 'yq-ffi', 'yq-service', 'yq-cli') {
    $manifest = Get-Content -Raw -LiteralPath (Join-Path $root "crates/$crate/Cargo.toml")
    if ($manifest -notmatch '(?m)^version\s*=\s*"([^"]+)"' -or $Matches[1] -ne $Version) {
        throw "$crate version does not match Flutter $build"
    }
}

if (!$IsccPath) {
    $compiler = Get-Command ISCC.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($compiler) { $IsccPath = $compiler.Source }
    else {
        foreach ($base in @([Environment]::GetFolderPath('ProgramFilesX86'), "$env:LOCALAPPDATA\Programs")) {
            $candidate = Join-Path $base 'Inno Setup 6/ISCC.exe'
            if (Test-Path -LiteralPath $candidate -PathType Leaf) { $IsccPath = $candidate; break }
        }
    }
}
if (!$IsccPath -or !(Test-Path -LiteralPath $IsccPath -PathType Leaf)) {
    throw 'Install Inno Setup 6 or supply -IsccPath pointing to ISCC.exe'
}

function Test-WindowsX64([string]$Path) {
    $reader = [IO.BinaryReader]::new([IO.File]::OpenRead($Path))
    try {
        if ($reader.ReadUInt16() -ne 0x5a4d) { return $false }
        $reader.BaseStream.Position = 0x3c
        $reader.BaseStream.Position = $reader.ReadUInt32()
        return $reader.ReadUInt32() -eq 0x4550 -and $reader.ReadUInt16() -eq 0x8664
    } finally {
        $reader.Dispose()
    }
}

# Copy individual approved files only. Stale DLLs, settings, logs, secrets and
# debugging files in a previously used Flutter release tree must stay local.
function Copy-ReleaseFile([string]$From, [string]$Relative, [string]$To) {
    $source = Join-Path $From $Relative
    if (!(Test-Path -LiteralPath $source -PathType Leaf)) { throw "Missing release file: $source" }
    $file = Get-Item -LiteralPath $source -Force
    if (!$file.Length -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Empty or linked release file: $source"
    }
    if ($file.Extension -in '.dll', '.exe' -and !(Test-WindowsX64 $file.FullName)) {
        throw "Expected a Windows x64 binary: $source"
    }
    $target = Join-Path $To $Relative
    [IO.Directory]::CreateDirectory((Split-Path $target -Parent)) | Out-Null
    Copy-Item -LiteralPath $file.FullName -Destination $target
}

# Use the Visual Studio redistributable set, never DLLs from System32, the
# developer's PATH, or an earlier Flutter output directory.
function Get-RedistDirectory {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio/Installer/vswhere.exe'
    if (Test-Path -LiteralPath $vswhere) {
        $install = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
        if ($install) {
            $base = Join-Path $install 'VC/Redist/MSVC'
            $versions = Get-ChildItem -LiteralPath $base -Directory |
                Where-Object Name -Match '^14\.\d+\.\d+$' |
                Sort-Object { [version]$_.Name } -Descending
            foreach ($versionDir in $versions) {
                $crt = Get-ChildItem -LiteralPath (Join-Path $versionDir.FullName 'x64') -Directory -Filter 'Microsoft.VC14*.CRT' -ErrorAction SilentlyContinue |
                    Sort-Object Name -Descending | Select-Object -First 1
                if ($crt) { return $crt.FullName }
            }
        }
    }
    throw 'Cannot find the Visual Studio x64 redistributable files. Supply -CrtDir pointing to Microsoft.VC14*.CRT.'
}

# These crate archives omit the parent workspace notices. The files here
# were fetched from the exact Git revisions recorded by cargo package.
function Get-PinnedNotices($Package, [Text.StringBuilder]$Notices) {
    $identity = "$($Package.name)@$($Package.version)"
    if ($identity -cin 'iroh-base@1.7.0', 'iroh-dns@1.7.0') {
        $project = 'iroh'
        $commit = '21eba9a79aacee3542db5ca2e820c8414e36f26f'
        $hashes = [ordered]@{
            'LICENSE-MIT' = 'F169ADB8124D3B005416D8485D00777C9A7BDD9099982C52A4493F9732E6D050'
            'LICENSE-APACHE' = '903131E2786F073A942FBF8FAE122D9E576E4DAD758C6DA7F9F2BA58FD8611AB'
        }
    } elseif ($identity -cin 'netwatch@0.20.3', 'portmapper@0.20.3') {
        $project = 'net-tools'
        $commit = '900a2e64d244f21bbf0dfd610506d511fae5a45a'
        $hashes = [ordered]@{
            'LICENSE-MIT' = '33616EC4C88B6E00DE66E6C06F1A55D80BB32A9D7939F3AA83D28E673A1ADCAE'
            'LICENSE-APACHE' = '7986218EC4EA89DE3511A843AE27FEA2584A525036C220FF7B26589179F07888'
        }
    } else {
        throw "No packaged notices for $identity. Review the upstream license before release."
    }
    $vcsFile = Join-Path (Split-Path $Package.manifest_path -Parent) '.cargo_vcs_info.json'
    $vcs = Get-Content -Raw -LiteralPath $vcsFile | ConvertFrom-Json
    if ($Package.repository -cne "https://github.com/n0-computer/$project" -or
        $vcs.git.sha1 -cne $commit -or $vcs.path_in_vcs -cne $Package.name) {
        throw "Unexpected upstream repository or revision for $identity"
    }
    [void]$Notices.AppendLine("Workspace notices from $($Package.repository)/tree/$commit")
    foreach ($file in $hashes.Keys) {
        $source = Join-Path $PSScriptRoot "notices/$project-$($Package.version)/$file"
        if ((Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash -ne $hashes[$file]) {
            throw "Invalid upstream notice for $identity ($file)"
        }
        Get-Item -LiteralPath $source
    }
}

function Write-RustInventory([string]$Directory) {
    Push-Location -LiteralPath $root
    try {
        # cargo tree limits the selection to normal dependencies of the three
        # shipped targets. metadata supplies license information, not a file list.
        $target = 'x86_64-pc-windows-msvc'
        $tree = cargo tree --locked --offline --target $target -p yq-ffi -p yq-service -p yq-cli --edges normal,no-proc-macro --prefix none --format '{p}'
        if ($LASTEXITCODE) { throw 'Could not resolve the locked Windows dependency inventory' }
        $selected = @{}
        foreach ($line in $tree) {
            if (!$line.Trim()) { continue }
            if ($line -notmatch '^([\w.-]+) v(\S+)') { throw 'Unrecognized Cargo tree entry' }
            if ($Matches[1] -in 'yq-ffi', 'yq-service', 'yq-cli', 'yq-core', 'yq-platform-windows') { continue }
            $selected[$Matches[0]] = $true
        }
        $metadata = cargo metadata --format-version 1 --filter-platform $target --locked --offline |
            ConvertFrom-Json -AsHashtable
        if ($LASTEXITCODE) { throw "Run cargo fetch --locked --target $target before packaging" }
        $packages = @($metadata.packages | Where-Object {
            $selected["$($_.name) v$($_.version)"]
        } | Sort-Object name, version)
        if (!$packages.Count -or $packages.Count -ne $selected.Count) {
            throw 'Missing or ambiguous package metadata in the Windows dependency inventory'
        }
        $notices = [Text.StringBuilder]::new()
        $rows = foreach ($package in $packages) {
            $name, $release = $package.name, $package.version
            $license = $package.license ?? 'NOASSERTION'
            $repository = $package.repository
            if ($repository -notmatch '^https?://[^@?#\s]+$') { $repository = '' }
            $crate = Split-Path $package.manifest_path -Parent
            $files = @(Get-ChildItem -LiteralPath $crate -File |
                Where-Object Name -Match '^(license|notice|licence|copying|copyright)([.\-_].*)?$' |
                Sort-Object Name)
            [void]$notices.AppendLine("===== $name $release ($license) =====")
            if (!$files.Count) {
                $files = @(Get-PinnedNotices $package $notices)
            }
            foreach ($file in $files) {
                if ($file.Attributes -band [IO.FileAttributes]::ReparsePoint) {
                    throw "Unexpected linked license in $name $release"
                }
                [void]$notices.AppendLine("--- $($file.Name) ---")
                [void]$notices.AppendLine([IO.File]::ReadAllText($file.FullName))
            }
            "$name`t$release`t$license`t$repository"
        }
        @("Crate`tVersion`tDeclared license`tRepository") + $rows |
            Set-Content -LiteralPath (Join-Path $Directory 'RUST_DEPENDENCIES.tsv') -Encoding utf8NoBOM
        [IO.File]::WriteAllText((Join-Path $Directory 'RUST_LICENSES.txt'), $notices.ToString())
    } finally {
        Pop-Location
    }
}

$parent = Split-Path $output -Parent
$stageName = '.yqdesk-' + [guid]::NewGuid().ToString('N')
$stage = Join-Path $parent $stageName
$payload = Join-Path $stage 'payload'
$artifacts = Join-Path $stage 'artifacts'
New-Item -Path $stage -ItemType Directory -Force:$false | Out-Null
try {
    [IO.Directory]::CreateDirectory($artifacts) | Out-Null
    $flutterFiles = @(
        'yqdesk_flutter.exe', 'flutter_windows.dll', 'native_assets.json',
        'data/icudtl.dat', 'data/app.so',
        'data/flutter_assets/AssetManifest.bin', 'data/flutter_assets/FontManifest.json',
        'data/flutter_assets/NativeAssetsManifest.json', 'data/flutter_assets/NOTICES.Z',
        'data/flutter_assets/assets/brand/yqdesk_icon.png',
        'data/flutter_assets/assets/brand/yqdesk_icon_dark.png',
        'data/flutter_assets/assets/brand/yqdesk_logo.png',
        'data/flutter_assets/assets/brand/yqdesk_logo_dark.png',
        'data/flutter_assets/fonts/MaterialIcons-Regular.otf',
        'data/flutter_assets/shaders/ink_sparkle.frag',
        'data/flutter_assets/shaders/stretch_effect.frag',
        'data/flutter_assets/packages/material_ui/shaders/ink_sparkle.frag'
    )
    foreach ($name in $flutterFiles) { Copy-ReleaseFile $FlutterReleaseDir $name $payload }
    foreach ($name in $flutterFiles -like 'data/flutter_assets/assets/brand/*') {
        $source = Join-Path $root ('app_flutter/' + $name.Substring('data/flutter_assets/'.Length))
        if ((Get-FileHash -LiteralPath $source).Hash -ne (Get-FileHash -LiteralPath (Join-Path $payload $name)).Hash) {
            throw "Rebuild Flutter for the current brand artwork: $name"
        }
    }
    & (Join-Path $PSScriptRoot 'test-brand-icon.ps1') -ExePath (Join-Path $payload 'yqdesk_flutter.exe')
    $runner = (Get-Item -LiteralPath (Join-Path $payload 'yqdesk_flutter.exe')).VersionInfo
    if ($runner.ProductVersion -ne $build -or $runner.ProductName -ne 'YQdesk' -or
        $runner.FileVersionRaw.ToString() -ne $windowsVersion -or $runner.ProductVersionRaw.ToString() -ne $windowsVersion) {
        throw "Rebuild the Flutter runner for YQdesk $build"
    }
    foreach ($name in 'yq_ffi.dll', 'yq-service.exe', 'yq-cli.exe') {
        Copy-ReleaseFile $RustReleaseDir $name $payload
    }
    if (!$CrtDir) { $CrtDir = Get-RedistDirectory }
    foreach ($name in 'msvcp140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll') {
        Copy-ReleaseFile $CrtDir $name $payload
        $signature = Get-AuthenticodeSignature -LiteralPath (Join-Path $payload $name)
        if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch '(^|,\s*)O=Microsoft Corporation(,|$)') {
            throw "Unexpected Visual C++ runtime signature: $name"
        }
    }
    Copy-ReleaseFile $root 'LICENSE' $payload
    foreach ($name in 'QUICK_START.zh-CN.md', 'THIRD_PARTY_NOTICES.md') {
        Copy-ReleaseFile (Join-Path $root 'docs') $name $payload
    }
    if ($IncludeGnb) {
        $vendor = Join-Path $root 'vendor/gnb-win64-1.7.0-winthreads'
        $lock = Get-Content -Raw -LiteralPath (Join-Path $PSScriptRoot 'gnb-win64.json') | ConvertFrom-Json -AsHashtable
        foreach ($name in $lock.files.Keys) {
            Copy-ReleaseFile $vendor $name (Join-Path $payload 'gnb')
        }
        & (Join-Path $PSScriptRoot 'prepare-gnb.ps1') -VerifyOnly -OutputDirectory (Join-Path $payload 'gnb')
    }
    Write-RustInventory $payload

    $zip = Join-Path $artifacts 'YQdesk-windows-x64.zip'
    $setup = Join-Path $artifacts "YQdesk-Setup-$Version-x64.exe"
    [IO.Compression.ZipFile]::CreateFromDirectory($payload, $zip)
    & python -B $guard --windows $zip
    if ($LASTEXITCODE) { throw 'Portable package failed source isolation checks' }
    # Cross-check every embedded file against the portable archive. Only the
    # installer we just built runs this check. Never run a supplied installer.
    $manifest = Join-Path $stage 'yqdesk-payload.sha256'
    $archive = [IO.Compression.ZipFile]::OpenRead($zip)
    try {
        $entries = @(foreach ($entry in $archive.Entries) {
            $stream = $entry.Open()
            try { $hash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($stream)) }
            finally { $stream.Dispose() }
            $hash + '  ' + $entry.FullName.Replace('/', '\')
        })
        $entries | Set-Content -LiteralPath $manifest -Encoding ascii
    } finally { $archive.Dispose() }
    # Embed only names from the fixed package allowlist in the uninstall
    # preflight. Never consult a mutable file list in the installed directory.
    $names = foreach ($row in $entries) {
        $name = $row.Substring(66)
        if ($name -cnotmatch '^[A-Za-z0-9_.-]+(\\[A-Za-z0-9_.-]+)*$' -or $name -match '(^|\\)\.\.?(\\|$)') {
            throw "Invalid payload path: $name"
        }
        $name
    }
    & $IsccPath '/Q' "/DAppVersion=$Version" "/DAppBuild=$buildNumber" "/DPackageDir=$payload" "/DPayloadManifest=$manifest" "/DPayloadNames=$($names -join '|')" "/O$artifacts" (Join-Path $PSScriptRoot 'yqdesk.iss')
    if ($LASTEXITCODE -or !(Test-Path -LiteralPath $setup -PathType Leaf) -or !(Get-Item -LiteralPath $setup).Length) {
        throw "Installer compilation failed (ISCC exit $LASTEXITCODE)"
    }
    & (Join-Path $PSScriptRoot 'test-brand-icon.ps1') -ExePath $setup
    & python -B $guard --setup $setup
    if ($LASTEXITCODE) { throw 'Installer failed source isolation checks' }
    $info = (Get-Item -LiteralPath $setup).VersionInfo
    if ($info.ProductVersion.Trim() -ne $build -or $info.FileVersion.Trim() -ne $build -or
        $info.FileVersionRaw.ToString() -ne $windowsVersion -or $info.ProductVersionRaw.ToString() -ne $windowsVersion) {
        throw "Incorrect installer build, expected $build"
    }
    # Running an EXE can leave its directory locked after process exit.
    # Keep the extraction probe outside the directory published atomically.
    $probeSetup = Join-Path $stage (Split-Path $setup -Leaf)
    $setupHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $setup).Hash
    [IO.File]::Copy($setup, $probeSetup, $false)
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $probeSetup).Hash -ne $setupHash) {
        throw 'Installer probe copy differs from the verified setup'
    }
    $probeLog = Join-Path $stage 'extraction.log'
    $probe = Start-Process -FilePath $probeSetup -WindowStyle Hidden -Wait -PassThru -ArgumentList @(
        '/CURRENTUSER', '/YQVERIFY', '/SP-', '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART',
        ('/LOG="' + $probeLog + '"')
    )
    # Release the probe handle before cleaning up staging.
    try { $probeExit = $probe.ExitCode } finally { $probe.Dispose() }
    # InitializeSetup returns False deliberately. A cancelled wizard or a
    # generic Setup exit code is not proof that extraction/hash checks ran.
    $success = "YQdesk verified $($entries.Count) embedded files"
    if (!(Test-Path -LiteralPath $probeLog) -or
        !(Select-String -LiteralPath $probeLog -SimpleMatch $success -Quiet)) {
        if (Test-Path -LiteralPath $probeLog) { Get-Content -LiteralPath $probeLog -Tail 15 | Write-Host }
        throw "Installer extraction check failed (exit $probeExit)"
    }
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $setup).Hash -ne $setupHash -or
        (Get-FileHash -Algorithm SHA256 -LiteralPath $probeSetup).Hash -ne $setupHash) {
        throw 'Installer changed during extraction verification'
    }
    Write-Host $success
    Get-FileHash -Algorithm SHA256 -LiteralPath $zip, $setup | ForEach-Object {
        '{0}  {1}' -f $_.Hash.ToLowerInvariant(), (Split-Path $_.Path -Leaf)
    } | Set-Content -LiteralPath (Join-Path $artifacts 'SHA256SUMS.txt') -Encoding ascii

    # Publish only the complete set. Directory.Move refuses an existing path,
    # even if another process created the requested output during compilation.
    if ((Resolve-Path -LiteralPath $artifacts).Path -ne (Join-Path $parent "$stageName/artifacts") -or
        (Split-Path $output -Parent) -ne $parent) {
        throw 'Unexpected staging or output directory'
    }
    # Windows may still be releasing the freshly run image. Retry only
    # transient access/sharing errors, never a collision or failed verification.
    for ($attempt = 0; ; $attempt++) {
        try {
            [IO.Directory]::Move($artifacts, $output)
            break
        } catch {
            $code = $_.Exception.GetBaseException().HResult -band 0xffff
            if ($code -notin 5, 32, 33 -or $attempt -ge 20 -or (Test-Path -LiteralPath $output)) {
                throw
            }
            Start-Sleep -Milliseconds 250
        }
    }
    Write-Host "YQdesk $build Windows package ready in $output"
} finally {
    $actual = (Resolve-Path -LiteralPath $stage).Path
    if ((Split-Path $actual -Parent) -eq $parent -and (Split-Path $actual -Leaf) -eq $stageName) {
        # A just-inspected DLL may still be held by Windows. Only retry
        # transient sharing errors in this build's private staging directory.
        for ($attempt = 0; ; $attempt++) {
            try {
                Remove-Item -LiteralPath $actual -Recurse -Force -ErrorAction Stop
                break
            } catch {
                $code = $_.Exception.GetBaseException().HResult -band 0xffff
                if ($code -notin 5, 32, 33 -or $attempt -ge 20) {
                    Write-Warning "Could not remove temporary build directory $actual ($($_.Exception.Message))"
                    break
                }
                Start-Sleep -Milliseconds 250
            }
        }
    }
}
