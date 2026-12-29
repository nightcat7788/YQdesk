#Requires -Version 7.0
# Executes locally built installers. Never supply an untrusted download.
# The previous package is optional. Both installs use the current-user hive.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$OutputDir,
    [string]$PreviousDir
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (!$IsWindows -or ![Environment]::Is64BitProcess) { throw 'Use 64-bit PowerShell on Windows' }
if ([Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator)) { throw 'Use a non-elevated test session' }
$identity = '{8F6E1C2A-3D49-4B8F-9A71-7E2D4C1B9F03}_is1'
$key = "Software\Microsoft\Windows\CurrentVersion\Uninstall\$identity"
$hkcu = "HKCU:\$key"
$hklm = "HKLM:\$key"
$quiet = @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART')
function Assert-NoUserInstall {
    if ((Test-Path -LiteralPath $hkcu) -or (Test-Path -LiteralPath "HKCU:\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\$identity")) {
        throw 'A current-user registration already exists. Use a clean test profile.'
    }
}
function Assert-ClientIdle {
    if (Get-Process -Name yqdesk_flutter -ErrorAction SilentlyContinue) { throw 'A desktop client is active. No tray application should be closed.' }
}
function Get-MachineBaseline {
    $service = Get-CimInstance Win32_Service -Filter "Name='YQdeskService'"
    if ($service) { "$($service.State)|$($service.StartMode)|$($service.ProcessId)|$($service.PathName)" }
    if (Test-Path -LiteralPath $hklm) {
        $item = Get-ItemProperty -LiteralPath $hklm
        "$($item.InstallLocation)|$($item.DisplayVersion)|$($item.UninstallString)"
        foreach ($name in 'yq-service.exe','yq_ffi.dll','yqdesk_flutter.exe','yq-cli.exe','gnb\gnb.exe','gnb\wintun.dll') {
            $file = Join-Path $item.InstallLocation $name
            if (Test-Path -LiteralPath $file -PathType Leaf) { "$name $((Get-FileHash -LiteralPath $file).Hash)" }
        }
    }
}
. (Join-Path $PSScriptRoot 'test-package-common.ps1')
function Invoke-InstallerProcess([string]$Exe, [string[]]$Options, [string]$Label, [switch]$ExpectBusy) {
    Assert-ClientIdle
    $log = Join-Path $root "$Label.log"
    $params = $quiet + $Options + @('/LOG="' + $log + '"')
    $proc = Start-Process -FilePath $Exe -ArgumentList $params -PassThru -WindowStyle Hidden -Wait
    try { $code = $proc.ExitCode } finally { $proc.Dispose() }
    if ($ExpectBusy) {
        if ($code -eq 0 -or !(Select-String -LiteralPath $log -SimpleMatch 'YQdesk blocked by busy file: yq-cli.exe' -Quiet)) {
            throw "$Label did not reject a locked file (exit $code). See $log"
        }
    } elseif ($code -ne 0) { throw "$Label failed (exit $code). See $log" }
    if ((@(Get-MachineBaseline) -join '|') -cne $baseline) { throw "$Label changed the machine installation or service" }
}
function Assert-OwnedUserRegistration([string]$Dir) {
    $record = Get-ItemProperty -LiteralPath $hkcu
    if ($record.InstallLocation.TrimEnd('\') -ne $Dir -or
        $record.UninstallString.Trim('"') -ne (Join-Path $Dir 'unins000.exe')) {
        throw 'Unexpected current-user installation. Refusing to invoke an unrelated uninstaller.'
    }
}
function Install-TestBuild($Package, [string]$Dir, [string]$Label, [switch]$ExpectBusy) {
    $options = @('/SP-', '/CURRENTUSER', '/NOCLOSEAPPLICATIONS', '/NORESTARTAPPLICATIONS', '/NOICONS',
        '/TASKS="!desktopicon,!installservice"', ('/DIR="' + $Dir + '"'))
    Invoke-InstallerProcess $Package.Installer $options $Label -ExpectBusy:$ExpectBusy
    Assert-OwnedUserRegistration $Dir
    $registered = Get-ItemProperty -LiteralPath $hkcu
    if ($registered.DisplayVersion -ne $Package.Version) { throw 'Incorrect registered version' }
    Assert-InstalledPayload $Package $Dir
    Write-Host "$Label verified $($Package.Files.Count) installed files and current-user registration"
}
function Invoke-UserLifecycle([string]$Scenario, $First, $Upgrade) {
    Assert-NoUserInstall
    $dir = Join-Path $root "$Scenario YQdesk"
    if (Test-Path -LiteralPath $dir) { throw 'Expected a new installation directory' }
    $uninstaller = Join-Path $dir 'unins000.exe'
    $marker = Join-Path $dir 'user-owned.txt'
    try {
        Install-TestBuild $First $dir "$Scenario-install"
        if (!$Upgrade) {
            # A sharing violation must cancel before files or registration go away.
            $lockFile = [IO.File]::Open((Join-Path $dir 'yq-cli.exe'), 'Open', 'Read', 'Read')
            try {
                Install-TestBuild $First $dir "$Scenario-blocked-upgrade" -ExpectBusy
                Invoke-InstallerProcess $uninstaller @() "$Scenario-blocked-uninstall" -ExpectBusy
                Assert-OwnedUserRegistration $dir
                Assert-InstalledPayload $First $dir
                Write-Host 'Locked upgrade and uninstall rejected. Original files and registration intact.'
            } finally { $lockFile.Dispose() }
        } else {
            [IO.File]::WriteAllText($marker, $token)
            Install-TestBuild $Upgrade $dir "$Scenario-upgrade"
            if ([IO.File]::ReadAllText($marker) -cne $token) { throw 'Upgrade removed user content' }
            # Reinstall over one damaged file inside this fixture only.
            $dll = Join-Path $dir 'gnb\wintun.dll'
            if ((Get-Item -LiteralPath $dll).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Unexpected link' }
            [IO.File]::WriteAllText($dll, 'fixture')
            Install-TestBuild $Upgrade $dir "$Scenario-repair"
        }
    } finally {
        if ((Test-Path -LiteralPath $uninstaller -PathType Leaf) -and (Test-Path -LiteralPath $hkcu)) {
            Assert-OwnedUserRegistration $dir
            Invoke-InstallerProcess $uninstaller @() "$Scenario-uninstall"
        }
    }
    Assert-NoUserInstall
    if ($Upgrade -and [IO.File]::ReadAllText($marker) -cne $token) { throw 'Uninstall removed user content' }
    if (Test-Path -LiteralPath $dir) {
        $leftovers = @(Get-ChildItem -LiteralPath $dir -Recurse -Force -File | Where-Object FullName -ne $marker)
        if ($leftovers.Count) { throw "Files left after uninstall: $($leftovers.Name -join ', ')" }
    }
    Write-Host "$Scenario uninstall verified. No application files or user registration remain."
}
Assert-NoUserInstall
Assert-ClientIdle
$current = Read-LocalPackage $OutputDir
$lock = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'gnb-win64.json') -Raw | ConvertFrom-Json -AsHashtable
foreach ($name in $lock.files.Keys) {
    if ($current.Files["gnb/$name"] -cne $lock.files[$name]) { throw "Bad GNB component $name" }
}
$previous = if ($PreviousDir) { Read-LocalPackage $PreviousDir } else { $current }
$baseline = @(Get-MachineBaseline) -join '|'
$token = [guid]::NewGuid().ToString('N')
$root = (New-Item -ItemType Directory -Path (Join-Path ([IO.Path]::GetTempPath()) "YQdesk-lifecycle-$token")).FullName
Write-Host "Lifecycle test logs in $root"
Invoke-UserLifecycle 'fresh' $current $null
Invoke-UserLifecycle 'upgrade' $previous $current
Write-Host 'Machine installation and service state unchanged.'
