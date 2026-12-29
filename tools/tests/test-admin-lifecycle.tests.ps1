#Requires -Version 7.0
# No SCM, registry, adapter creation or installer calls. Test the same gates
# as the elevated run and exercise upgrade sequencing with local fixtures.
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '../../packaging/windows/test-admin-lifecycle.ps1')

function Assert-Rejected([scriptblock]$Action, [string]$Message) {
    try { & $Action } catch {
        if ($_.Exception.Message -notlike "*$Message*") { throw }
        return
    }
    throw "Unexpected success ($Message)"
}
Assert-LabTarget 'LAB-1' 'lab-1' @()
Assert-Rejected { Assert-LabTarget 'LAB-1' 'LAB-2' @() } 'exact name'
Assert-Rejected { Assert-LabTarget '' 'LAB-2' @() } 'exact name'
foreach ($problem in 'existing-service','not-elevated','user-profile','machine-install','data-override','desktop-client') {
    Assert-Rejected { Assert-LabTarget 'LAB-1' 'LAB-1' @($problem) } $problem
}
$boot = 638888888888888888L
$state = @{ machine='lab-1'; setup='new'; boot=$boot; stage='Install' } | ConvertTo-Json | ConvertFrom-Json -AsHashtable
Assert-Rejected { Assert-LabCheckpoint $state AfterReboot $boot 'lab-1' 'new' } 'restart'
Assert-Rejected { Assert-LabCheckpoint $state AfterReboot ($boot-1) 'lab-1' 'new' } 'restart'
Assert-Rejected { Assert-LabCheckpoint $state Uninstall $boot 'lab-1' 'new' } 'AfterReboot'
$boot++
Assert-Rejected { Assert-LabCheckpoint $state AfterReboot $boot 'lab-2' 'new' } 'Checkpoint'
Assert-Rejected { Assert-LabCheckpoint $state AfterReboot $boot 'lab-1' 'old' } 'Checkpoint'
Assert-LabCheckpoint $state AfterReboot $boot 'lab-1' 'new'
$state.boot = $boot
$state.stage = 'AfterReboot'
Assert-LabCheckpoint $state Uninstall $boot 'lab-1' 'new'
Assert-Rejected { Assert-LabCheckpoint $state Uninstall ($boot+1) 'lab-1' 'new' } 'AfterReboot'
$exe = 'C:\Program Files\YQdesk\yq-service.exe'
$service = @{ State='Running'; StartName='LocalSystem'; StartMode='Auto'; PathName="""$exe"" --service"; ProcessId=50 }
Assert-LabService $service $exe Running
Assert-Rejected { Assert-LabService $service $exe Stopped } 'SCM'
foreach ($field in 'State','StartName','StartMode','PathName','ProcessId') {
    $bad = $service.Clone()
    $bad[$field] = if ($field -eq 'ProcessId') { 0 } else { 'wrong' }
    Assert-Rejected { Assert-LabService $bad $exe Running } 'SCM'
}
$agent = @{ ProcessId=51; ParentProcessId=50; ExecutablePath=$exe; CommandLine="""$exe"" --agent --session-id 1" }
$status = @{ pid=51; updatedUnixMs=7000; running=$true; beingControlled=$false }
if (!(Test-LabAgent $status 12000 $agent $service $exe)) { throw 'Valid 5000ms status rejected' }
foreach ($time in 6999,12001) {
    if (Test-LabAgent $status $time $agent $service $exe) { throw 'Stale or future status accepted' }
}
foreach ($field in 'ProcessId','ParentProcessId','ExecutablePath','CommandLine') {
    $bad = $agent.Clone()
    $bad[$field] = if ($field -match 'Id$') { 0 } else { 'wrong' }
    if (Test-LabAgent $status 7001 $bad $service $exe) { throw "Accepted invalid agent $field" }
}
foreach ($field in 'running','beingControlled') {
    $bad = $status.Clone()
    $bad[$field] = !$bad[$field]
    if (Test-LabAgent $bad 7001 $agent $service $exe) { throw "Accepted invalid status $field" }
}

& {
    $app = (New-Item -ItemType Directory -Path (Join-Path ([IO.Path]::GetTempPath()) ('yq-lab-' + [guid]::NewGuid()))).FullName
    $keyFile = Join-Path $app 'identity.fixture'
    $cli = Join-Path $app 'yq-cli.exe'
    $previous = @{ Installer='old'; Files=@{} }
    $current = @{ Installer='new'; Files=@{} }
    $calls = [Collections.Generic.List[string]]::new()
    function Invoke-LabProcess([string]$Path, [string[]]$Options, [string]$Label, [switch]$Busy) {
        if ($Label -eq 'install' -and ($Path -ne 'old' -or '/TASKS="installservice,!desktopicon"' -notin $Options)) {
            throw 'Previous service installation not requested'
        }
        if ($Label -like '*upgrade' -and $Path -ne 'new') { throw 'Wrong upgrade build' }
        if ($Label -eq 'blocked-upgrade' -and !$Busy) { throw 'Lock not verified' }
        $calls.Add($Label)
    }
    function Assert-LabInstall($Package, [string]$Expected, [string]$NodeHash) {
        if ($calls.Count -gt 1 -and (Get-FileHash -LiteralPath $keyFile).Hash -cne $NodeHash) { throw 'Identity missing' }
        $calls.Add("$($Package.Installer)-$Expected")
    }
    try {
        'fixture' | Set-Content -LiteralPath $keyFile
        'fixture' | Set-Content -LiteralPath $cli
        $current.Files['yq-cli.exe'] = (Get-FileHash -LiteralPath $cli).Hash
        Assert-InstalledPayload $current $app
        'changed' | Set-Content -LiteralPath $cli
        Assert-Rejected { Assert-InstalledPayload $current $app } 'mismatch'
        Assert-Rejected { Test-YqWintun $cli } 'pinned build'
        $null = Invoke-LabInstall
        if (($calls -join ',') -cne 'install,old-Running,blocked-upgrade,old-Running,upgrade,new-Running,stop,new-Stopped,repair,new-Stopped,start,new-Running') {
            throw 'Unexpected service sequence'
        }
    } finally {
        Remove-Item -LiteralPath $keyFile,$cli -ErrorAction SilentlyContinue
        [IO.Directory]::Delete($app)
    }
}
Write-Host 'Admin guard, boot, SCM, agent freshness, payload and upgrade fixture tests passed.'
