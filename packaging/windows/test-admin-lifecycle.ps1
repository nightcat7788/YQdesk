#Requires -Version 7.0
# Only use an authenticated local lab kit on a disposable x64 Windows machine.
# The default phase reads the package and machine inventory without installing.
[CmdletBinding()]
param(
    [ValidateSet('Preflight','Install','AfterReboot','Uninstall')]
    [string]$Phase = 'Preflight',
    [string]$OutputDir = (Join-Path $PSScriptRoot '../../current'),
    [string]$PreviousDir = (Join-Path $PSScriptRoot '../../previous'),
    [string]$TestMachine
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'test-package-common.ps1')
. (Join-Path $PSScriptRoot 'test-wintun.ps1')

function Get-LabService {
    Get-CimInstance Win32_Service -Filter "Name='YQdeskService'" -ErrorAction Stop
}
function Get-LabBoot {
    (Get-CimInstance Win32_OperatingSystem).LastBootUpTime.ToUniversalTime().Ticks
}
function Get-LabBlockers {
    if (Get-LabService) { 'existing-service' }
    if (Test-Path -LiteralPath 'HKLM:\SYSTEM\CurrentControlSet\Services\YQdeskService') { 'service-registration' }
    if (Test-Path -LiteralPath $registration) { 'machine-install' }
    if (Test-Path -LiteralPath $app) { 'application-directory' }
    if (Test-Path -LiteralPath $data) { 'service-data' }
    if (Test-Path -LiteralPath $lab) { 'earlier-lab' }
}
function Get-LabCommonBlockers {
    if (!$admin) { 'not-elevated' }
    if ($env:YQDESK_PROGRAM_DATA -or [Environment]::GetEnvironmentVariable('YQDESK_PROGRAM_DATA','Machine')) {
        'data-override'
    }
    if (Test-Path -LiteralPath "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$product") { 'user-install' }
    if (Test-Path -LiteralPath (Join-Path $env:LOCALAPPDATA 'YQdesk')) { 'user-profile' }
    if (Get-Process -Name yqdesk_flutter -ErrorAction SilentlyContinue) { 'desktop-client' }
}
function Assert-LabTarget([string]$Expected, [string]$Actual, [string[]]$Blockers) {
    if (!$Actual -or !$Expected -or $Expected -ne $Actual) { throw 'Pass the exact name of the isolated test machine' }
    if ($Blockers.Count) { throw "Refusing this machine ($($Blockers -join ', '))" }
}
function Assert-LabCheckpoint($State, [string]$Step, [long]$Boot, [string]$Machine, [string]$Digest) {
    if ($State.machine -ne $Machine -or $State.setup -cne $Digest -or $State.boot -isnot [long] -or $State.boot -le 0) {
        throw 'Checkpoint does not match the machine or current build'
    }
    if ($Step -eq 'AfterReboot') {
        if ($State.stage -cne 'Install' -or $Boot -le $State.boot) { throw 'A full Windows restart after Install is required' }
    } elseif ($Step -ne 'Uninstall' -or $State.stage -cne 'AfterReboot' -or $Boot -ne $State.boot) {
        throw 'Uninstall requires a successful AfterReboot in this boot'
    }
}
function Assert-LabService($Service, [string]$Exe, [string]$Expected) {
    if (!$Service -or $Service.State -ne $Expected -or $Service.StartName -ne 'LocalSystem' -or
        $Service.StartMode -ne 'Auto' -or $Service.PathName -notin @("""$Exe"" --service","$Exe --service") -or
        (($Expected -eq 'Running') -ne ($Service.ProcessId -gt 0))) {
        throw "SCM state, account, start mode or image did not match ($Expected)"
    }
}
function Test-LabAgent($Status, [long]$Now, $Process, $Service, [string]$Exe) {
    $age = $Now - $Status.updatedUnixMs
    return $Status.running -is [bool] -and $Status.running -and $Status.beingControlled -is [bool] -and
        !$Status.beingControlled -and $age -ge 0 -and $age -le 5000 -and $Status.pid -gt 0 -and
        $null -ne $Process -and $Process.ProcessId -eq $Status.pid -and $Process.ParentProcessId -eq $Service.ProcessId -and
        $Process.ExecutablePath -eq $Exe -and $Process.CommandLine -match '\s--agent\s'
}
function Assert-LabAgent($Service) {
    $deadline = [Diagnostics.Stopwatch]::StartNew()
    do {
        $status = $null
        try { $status = Get-Content -LiteralPath (Join-Path $data 'service_status.json') -Raw | ConvertFrom-Json }
        catch { } # The service rewrites this file in place.
        if ($status) {
            if ($status.beingControlled) { throw 'Refusing to interrupt a live remote session' }
            $worker = Get-CimInstance Win32_Process -Filter "ProcessId=$([uint32]$status.pid)"
            if (Test-LabAgent $status ([DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()) $worker $Service $exe) { return }
        }
        Start-Sleep -Milliseconds 250
    } while ($deadline.ElapsedMilliseconds -lt 15000)
    throw 'Missing fresh status from the active service agent'
}
function Assert-LabInstall($Package, [string]$Expected, [string]$NodeHash) {
    $record = Get-ItemProperty -LiteralPath $registration
    if ($record.InstallLocation.TrimEnd('\') -ne $app -or $record.DisplayVersion -ne $Package.Version -or
        $record.UninstallString.Trim('"') -ne $remove) { throw 'Unexpected HKLM installation' }
    Assert-InstalledPayload $Package $app
    $svc = Get-LabService
    Assert-LabService $svc $exe $Expected
    if ($Expected -eq 'Running') { Assert-LabAgent $svc }
    if ($NodeHash -and (Get-FileHash -LiteralPath $keyFile).Hash -cne $NodeHash) { throw 'Machine identity changed' }
    Write-Host "Verified $($Package.Files.Count) installed files, registration and $Expected service"
}
function Invoke-LabProcess([string]$Path, [string[]]$Options, [string]$Label, [switch]$Busy) {
    Assert-LabTarget $TestMachine $env:COMPUTERNAME @(Get-LabCommonBlockers)
    $log = Join-Path $lab "$Label.log"
    if ($Path -ne $exe) {
        $Options += @('/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART',('/LOG="' + $log + '"'))
    }
    $proc = Start-Process -FilePath $Path -ArgumentList $Options -Wait -PassThru -WindowStyle Hidden
    try { $code = $proc.ExitCode } finally { $proc.Dispose() }
    if ($Busy) {
        if (!$code -or !(Select-String -LiteralPath $log -SimpleMatch 'YQdesk blocked by busy file: yq-cli.exe' -Quiet) -or
            !(Select-String -LiteralPath $log -SimpleMatch 'YQdeskService restored to running state' -Quiet)) {
            throw "Missing lock rejection or service recovery in $log"
        }
    } elseif ($code) { throw "$Label exited with $code. Inspect $lab" }
}
function Invoke-LabInstall {
    $opts = @('/ALLUSERS','/SP-','/NOICONS','/NOCLOSEAPPLICATIONS','/NORESTARTAPPLICATIONS',('/DIR="' + $app + '"'))
    $upgrade = $opts + '/TASKS="!installservice,!desktopicon"'
    Invoke-LabProcess $previous.Installer ($opts + '/TASKS="installservice,!desktopicon"') 'install'
    Assert-LabInstall $previous Running
    $identity = (Get-FileHash -LiteralPath $keyFile).Hash
    $lock = [IO.File]::Open((Join-Path $app 'yq-cli.exe'), 'Open', 'Read', 'Read')
    try {
        Invoke-LabProcess $current.Installer $upgrade 'blocked-upgrade' -Busy
        Assert-LabInstall $previous Running $identity
    } finally { $lock.Dispose() }
    Invoke-LabProcess $current.Installer $upgrade 'upgrade'
    Assert-LabInstall $current Running $identity
    Invoke-LabProcess $exe @('stop') 'stop'
    Assert-LabInstall $current Stopped $identity
    Invoke-LabProcess $current.Installer $upgrade 'repair'
    Assert-LabInstall $current Stopped $identity
    Invoke-LabProcess $exe @('start') 'start'
    Assert-LabInstall $current Running $identity
    return $identity
}
function Invoke-LabUninstall($State) {
    $lock = [IO.File]::Open((Join-Path $app 'yq-cli.exe'), 'Open', 'Read', 'Read')
    try {
        Invoke-LabProcess $remove @() 'blocked-uninstall' -Busy
        Assert-LabInstall $current Running $State.identity
    } finally { $lock.Dispose() }
    if ((Get-FileHash -LiteralPath $remove).Hash -cne $State.uninstaller) { throw 'Uninstaller changed' }
    Invoke-LabProcess $remove @() 'uninstall'
    for ($i = 0; $i -lt 40; $i++) {
        if (!(Get-LabService) -and !(Test-Path -LiteralPath $remove)) { break }
        Start-Sleep -Milliseconds 250
    }
    if ((Get-LabService) -or (Test-Path -LiteralPath $registration) -or
        (Test-Path -LiteralPath 'HKLM:\SYSTEM\CurrentControlSet\Services\YQdeskService') -or
        (Get-CimInstance Win32_Process -Filter "Name='yq-service.exe'" | Where-Object ExecutablePath -eq $exe)) {
        throw 'Service, agent or registration remains'
    }
    foreach ($name in @($current.Files.Keys) + @($previous.Files.Keys) + @('unins000.exe','unins000.dat')) {
        if (Test-Path -LiteralPath (Join-Path $app $name)) { throw "File remains after uninstall ($name)" }
    }
    if ((Get-FileHash -LiteralPath $keyFile).Hash -cne $State.identity) { throw 'Uninstall changed machine identity' }
}
function Invoke-LabLifecycle {
    if (!$IsWindows -or ![Environment]::Is64BitProcess) { throw 'Run in 64-bit PowerShell on Windows' }
    $admin = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator)
    $product = '{8F6E1C2A-3D49-4B8F-9A71-7E2D4C1B9F03}_is1'
    $registration = "HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$product"
    $app = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'YQdesk'
    $data = Join-Path ([Environment]::GetFolderPath('CommonApplicationData')) 'YQdesk'
    $lab = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'YQdesk-Phase4-Lab'
    $exe = Join-Path $app 'yq-service.exe'
    $remove = Join-Path $app 'unins000.exe'
    $keyFile = Join-Path $data 'private/node.key'
    $checkpoint = Join-Path $data 'private/phase4-checkpoint.json'
    $blockers = @(Get-LabCommonBlockers)
    if ($Phase -in 'Install','Preflight') { $blockers += @(Get-LabBlockers) }
    if ($Phase -ne 'Preflight') { Assert-LabTarget $TestMachine $env:COMPUTERNAME $blockers }
    $current = Read-LocalPackage $OutputDir
    $previous = Read-LocalPackage $PreviousDir
    if ($current.Hash -ceq $previous.Hash) { throw 'Two distinct builds are required' }
    $pins = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'gnb-win64.json') -Raw | ConvertFrom-Json -AsHashtable
    foreach ($package in $current, $previous) {
        foreach ($name in $pins.files.Keys) {
            if ($package.Files["gnb/$name"] -cne $pins.files[$name]) { throw "Incorrect component $name" }
        }
        foreach ($name in 'yq-service.exe','yq-cli.exe','yq_ffi.dll') {
            if (!$package.Files.ContainsKey($name)) { throw "Missing $name" }
        }
    }
    if ($Phase -eq 'Preflight') {
        return [pscustomobject]@{ phase=$Phase; readyForInstall=(!$blockers.Count); blockers=$blockers
            previous=$previous.Hash; current=$current.Hash }
    }
    $boot = Get-LabBoot
    if ($Phase -eq 'Install') {
        $null = New-Item -ItemType Directory -Path $lab
        $identity = Invoke-LabInstall
        $state = [ordered]@{ machine=$TestMachine; setup=$current.Hash; previous=$previous.Hash; boot=$boot
            stage=$Phase; identity=$identity; uninstaller=(Get-FileHash -LiteralPath $remove).Hash }
    } else {
        foreach ($path in $app,$lab,$data,(Join-Path $data 'private'),$checkpoint,$remove) {
            if ((Get-Item -LiteralPath $path).Attributes -band [IO.FileAttributes]::ReparsePoint) {
                throw 'Unexpected link in test installation'
            }
        }
        $state = Get-Content -LiteralPath $checkpoint -Raw | ConvertFrom-Json -AsHashtable
        Assert-LabCheckpoint $state $Phase $boot $env:COMPUTERNAME $current.Hash
        if ($state.previous -cne $previous.Hash -or (Get-FileHash -LiteralPath $remove).Hash -cne $state.uninstaller) {
            throw 'Changed test build or uninstaller'
        }
        # No attempt to start or repair the service after the OS restart.
        Assert-LabInstall $current Running $state.identity
    }
    $result = [ordered]@{ phase=$Phase; previous=$previous.Hash; current=$current.Hash; boot=$boot }
    if ($Phase -eq 'Uninstall') {
        Invoke-LabUninstall $state
        $result.serviceRemoved = $true
    } else {
        $result.wintun = Test-YqWintun -Dll (Join-Path $app 'gnb/wintun.dll') -CreateAdapter
        Assert-LabInstall $current Running $state.identity
    }
    $state.boot = $boot
    $state.stage = $Phase
    $state | ConvertTo-Json | Set-Content -LiteralPath $checkpoint -Encoding utf8
    $result | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $lab "$Phase.json") -Encoding utf8
    return [pscustomobject]$result
}
if ($MyInvocation.InvocationName -ne '.') {
    $outcome = Invoke-LabLifecycle
    $outcome | ConvertTo-Json
    if ($Phase -eq 'Preflight' -and !$outcome.readyForInstall) { exit 2 }
}
