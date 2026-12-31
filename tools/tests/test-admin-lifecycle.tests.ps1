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
& {
    $previous = @{ Hash=('A' * 64); PortableHash=('B' * 64) }
    $current = @{ Hash=('C' * 64); PortableHash=('D' * 64) }
    $removeHash = 'E' * 64
    $record = @{ setup=$current.Hash; previous=$previous.Hash; uninstaller=$removeHash
        currentPortable=$current.PortableHash; previousPortable=$previous.PortableHash
        identity=('F' * 64); access=('0' * 64) } | ConvertTo-Json | ConvertFrom-Json -AsHashtable
    Assert-LabEvidence $record $previous $current $removeHash
    foreach ($field in $record.Keys) {
        foreach ($value in '', 'x', ('1' * 63), @(1,2)) {
            $bad = $record.Clone()
            $bad[$field] = $value
            Assert-Rejected { Assert-LabEvidence $bad $previous $current $removeHash } 'Invalid checkpoint'
        }
        $bad = $record.Clone()
        $bad.Remove($field)
        Assert-Rejected { Assert-LabEvidence $bad $previous $current $removeHash } 'Invalid checkpoint'
        if ($field -notin 'identity','access') {
            $bad[$field] = '9' * 64
            Assert-Rejected { Assert-LabEvidence $bad $previous $current $removeHash } 'Changed test build'
        }
    }
}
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
$accessStatus = @{ allowRemote=$false; hasFixedPassword=$false; accountBound=$false }
$accessHash = Get-LabAccessDigest $accessStatus 'directory' 'key'
foreach ($field in 'allowRemote','hasFixedPassword','accountBound') {
    $changed = $accessStatus.Clone()
    $changed[$field] = $true
    if ((Get-LabAccessDigest $changed 'directory' 'key') -ceq $accessHash) { throw "Missed access change $field" }
    $changed[$field] = 'true'
    Assert-Rejected { Get-LabAccessDigest $changed 'directory' 'key' } 'access settings'
}
if ((Get-LabAccessDigest $accessStatus 'changed' 'key') -ceq $accessHash -or
    (Get-LabAccessDigest $accessStatus 'directory' 'changed') -ceq $accessHash) { throw 'Missed ACL change' }
$week3 = @{ Hash='week3'; Build='0.5.0+6'; Version='0.5.0+6' }
$week2 = @{ Hash='week2'; Build='0.5.0+5'; Version='0.5.0' }
$week4 = @{ Hash='week4'; Build='0.5.0+7'; Version='0.5.0+7' }
Assert-UpgradePair $week3 $week4
if ((Test-DowngradeGuard $week2) -or !(Test-DowngradeGuard $week3)) { throw 'Wrong reverse test selection' }
if (Test-DowngradeGuard @{ Build='0.5.0+5'; Version='0.5.0+5' }) { throw 'Legacy rollback test selected' }
Assert-UpgradePair $week2 $week3
Assert-UpgradePair @{ Hash='old'; Build='0.3.0+99' } $week3
Assert-UpgradePair $week3 @{ Hash='future'; Build='0.5.0+10'; Version='0.5.0+10' }
Assert-Rejected { Assert-UpgradePair $week3 $week2 } 'register its full build'
foreach ($build in '0.5.0+6', '0.5.0+10', '0.6.0+1') {
    Assert-Rejected { Assert-UpgradePair @{ Hash='different'; Build=$build } $week3 } 'strictly newer'
}
Assert-Rejected { Assert-UpgradePair @{ Hash='week3'; Build='0.5.0+5' } $week3 } 'strictly newer'

& {
    function New-LabRuntimeFixture([string]$Build, [string]$LockName) {
        $path = Join-Path $PSScriptRoot "../../packaging/windows/$LockName"
        $lock = Get-Content -Raw -LiteralPath $path | ConvertFrom-Json -AsHashtable
        $files = @{'yq-cli.exe'=('C' * 64)}
        foreach ($name in $lock.files.Keys) { $files["gnb/$name"] = $lock.files[$name] }
        return @{Build=$Build; Files=$files}
    }
    $old = New-LabRuntimeFixture '0.5.0+17' 'gnb-win64-0.5.0-17.json'
    $legacy = New-LabRuntimeFixture '0.5.0+23' 'gnb-win64-0.5.0-18-23.json'
    $new = New-LabRuntimeFixture '0.5.0+24' 'gnb-win64.json'
    Assert-LabGnbPayload $old -Previous
    foreach ($revision in 18..23) {
        $baseline = @{Build="0.5.0+$revision"; Files=$legacy.Files}
        Assert-LabGnbPayload $baseline -Previous
        Assert-Rejected { Assert-LabGnbPayload $baseline } 'Unsupported GNB lab build'
        Assert-Rejected { Assert-LabGnbPayload @{Build=$baseline.Build; Files=$new.Files} -Previous } 'Incorrect GNB component'
        Assert-Rejected { Assert-LabGnbPayload @{Build=$baseline.Build; Files=$old.Files} -Previous } 'Incorrect GNB component'
    }
    Assert-LabGnbPayload $new
    Assert-LabGnbPayload $new -Previous
    Assert-Rejected { Assert-LabGnbPayload $old } 'Unsupported GNB lab build'
    Assert-Rejected { Assert-LabGnbPayload @{Build='0.5.0+16'; Files=$old.Files} -Previous } 'Unsupported GNB lab build'
    Assert-Rejected { Assert-LabGnbPayload @{Build=$old.Build; Files=$new.Files} -Previous } 'Incorrect GNB component'
    Assert-Rejected { Assert-LabGnbPayload @{Build=$old.Build; Files=$legacy.Files} -Previous } 'Incorrect GNB component'
    foreach ($previous in $old, $legacy) {
        $mixed = @{Build=$new.Build; Files=$previous.Files}
        Assert-Rejected { Assert-LabGnbPayload $mixed } 'Incorrect GNB component'
        Assert-Rejected { Assert-LabGnbPayload $mixed -Previous } 'Incorrect GNB component'
        $mixed.Files = $new.Files.Clone()
        $mixed.Files['gnb/gnb.exe'] = $previous.Files['gnb/gnb.exe']
        Assert-Rejected { Assert-LabGnbPayload $mixed } 'Incorrect GNB component gnb.exe'
    }
    foreach ($pkg in $old, $legacy, $new) {
        $isOld = $pkg.Build -cne $new.Build
        foreach ($path in @($pkg.Files.Keys | Where-Object { $_ -like 'gnb/*' })) {
            $bad = @{Build=$pkg.Build; Files=$pkg.Files.Clone()}
            $bad.Files[$path] = '0' * 64
            Assert-Rejected { Assert-LabGnbPayload $bad -Previous:$isOld } 'Incorrect GNB component'
            $bad.Files.Remove($path)
            Assert-Rejected { Assert-LabGnbPayload $bad -Previous:$isOld } 'component count'
            $bad.Files[$path.Replace('gnb/', 'GNB/')] = $pkg.Files[$path]
            Assert-Rejected { Assert-LabGnbPayload $bad -Previous:$isOld } 'Incorrect GNB component'
        }
        $bad = @{Build=$pkg.Build; Files=$pkg.Files.Clone()}
        $bad.Files['gnb/extra.exe'] = 'F' * 64
        Assert-Rejected { Assert-LabGnbPayload $bad -Previous:$isOld } 'component count'
    }
}

& {
    $app = (New-Item -ItemType Directory -Path (Join-Path ([IO.Path]::GetTempPath()) ('yq-lab-' + [guid]::NewGuid()))).FullName
    $keyFile = Join-Path $app 'identity.fixture'
    $cli = Join-Path $app 'yq-cli.exe'
    $remove = Join-Path $app 'remove.fixture'
    $previous = @{ Installer='old'; Files=@{}; Build=$week2.Build; Version=$week2.Version }
    $current = @{ Installer='new'; Files=@{} }
    $calls = [Collections.Generic.List[string]]::new()
    $mockService = @{ ProcessId=100 }
    $interrupt = $false
    function Get-LabService { $mockService }
    function Invoke-LabProcess([string]$Path, [string[]]$Options, [string]$Label, [switch]$Busy, [switch]$Downgrade) {
        if ($Label -eq 'install' -and ($Path -ne 'old' -or '/TASKS="installservice,!desktopicon"' -notin $Options)) {
            throw 'Previous service installation not requested'
        }
        if ($Label -like '*upgrade' -and $Path -ne 'new') { throw 'Wrong upgrade build' }
        if ($Label -eq 'blocked-upgrade' -and !$Busy) { throw 'Lock not verified' }
        if ($Label -eq 'blocked-downgrade') {
            if (!$Downgrade -or $Path -ne 'old' -or '/TASKS="!installservice,!desktopicon"' -notin $Options) {
                throw 'Wrong downgrade probe'
            }
            if ($interrupt) { $mockService.ProcessId++ }
        }
        $calls.Add($Label)
    }
    function Assert-LabInstall($Package, [string]$Expected, [string]$NodeHash, [string]$AccessHash) {
        if ($calls.Count -gt 1 -and (Get-FileHash -LiteralPath $keyFile).Hash -cne $NodeHash) { throw 'Identity missing' }
        if ($calls.Count -gt 1 -and $Expected -eq 'Running' -and $AccessHash -cne 'original') { throw 'Access baseline missing' }
        if ($calls.Count -eq 1) { Write-Output 'original' }
        $calls.Add("$($Package.Installer)-$Expected")
    }
    try {
        'fixture' | Set-Content -LiteralPath $keyFile
        'fixture' | Set-Content -LiteralPath $cli
        'fixture' | Set-Content -LiteralPath $remove
        $current.Files['yq-cli.exe'] = (Get-FileHash -LiteralPath $cli).Hash
        Assert-InstalledPayload $current $app
        'changed' | Set-Content -LiteralPath $cli
        Assert-Rejected { Assert-InstalledPayload $current $app } 'mismatch'
        Assert-Rejected { Test-YqWintun $cli } 'pinned build'
        'fixture YQdesk upgrade 0.5.0.5 to 0.5.0+6' | Set-Content -LiteralPath $cli
        Assert-SetupAction $cli $week2 $week3
        Assert-Rejected { Assert-SetupAction $cli $week3 $week3 -Repair } 'Missing installer decision'
        'fixture YQdesk repair 0.5.0+60' | Set-Content -LiteralPath $cli
        Assert-Rejected { Assert-SetupAction $cli $week3 $week3 -Repair } 'Missing installer decision'
        'fixture YQdesk repair 0.5.0+6' | Set-Content -LiteralPath $cli
        Assert-SetupAction $cli $week3 $week3 -Repair
        Assert-Rejected { Assert-DowngradeBlocked 4 $cli $week3 $week4 } 'Missing downgrade rejection'
        'fixture YQdesk version check blocked installation: A newer YQdesk build (0.5.0.7) is installed. Use that build or a later installer instead of 0.5.0+6.' | Set-Content -LiteralPath $cli
        Assert-DowngradeBlocked 4 $cli $week3 $week4
        Assert-Rejected { Assert-DowngradeBlocked 0 $cli $week3 $week4 } 'Missing downgrade rejection'
        Assert-Rejected { Assert-DowngradeBlocked 4 $cli $week2 $week4 } 'Missing downgrade rejection'
        Assert-Rejected { Assert-DowngradeBlocked 4 $cli $week3 $week3 } 'Missing downgrade rejection'
        $baseline = Invoke-LabInstall
        if ($baseline.access -cne 'original' -or $baseline.identity -cne (Get-FileHash -LiteralPath $keyFile).Hash) {
            throw 'Missing access or identity checkpoint'
        }
        if (($calls -join ',') -cne 'install,old-Running,blocked-upgrade,old-Running,upgrade,new-Running,stop,new-Stopped,repair,new-Stopped,start,new-Running') {
            throw 'Unexpected service sequence'
        }
        $previous.Build = $week3.Build
        $previous.Version = $week3.Version
        $calls.Clear()
        $null = Invoke-LabInstall
        if (($calls -join ',') -cne 'install,old-Running,blocked-upgrade,old-Running,upgrade,new-Running,blocked-downgrade,new-Running,stop,new-Stopped,repair,new-Stopped,start,new-Running') {
            throw 'Missing rollback guard or incorrect service sequence'
        }
        $calls.Clear()
        $interrupt = $true
        Assert-Rejected { Invoke-LabInstall } 'Downgrade interrupted service'
    } finally {
        Remove-Item -LiteralPath $keyFile,$cli,$remove -ErrorAction SilentlyContinue
        [IO.Directory]::Delete($app)
    }
}
Write-Host 'Admin guard, boot, SCM, agent freshness, permissions, payload, version and upgrade fixture tests passed.'
