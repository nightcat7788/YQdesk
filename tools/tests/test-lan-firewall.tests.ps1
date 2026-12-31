#Requires -Version 7.0
# No registry, file, service, NetSecurity module or real firewall access.
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$file = Join-Path $PSScriptRoot '../../packaging/windows/lan-firewall.ps1'
$tree = [System.Management.Automation.Language.Parser]::ParseFile($file, [ref]$null, [ref]$null)
$logic = $tree.Find({ param($node)
    $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and
    $node.Name -eq 'Invoke-YqdeskLanRule'
}, $false)
$commands = $logic.FindAll({ param($node)
    $node -is [System.Management.Automation.Language.CommandAst]
}, $true)
foreach ($command in $commands) {
    if ($command.GetCommandName() -notin @(
        'Where-Object','Out-Null','Get-NetFirewallRule','New-NetFirewallRule','Remove-NetFirewallRule',
        'Get-NetFirewallApplicationFilter','Get-NetFirewallAddressFilter','Get-NetFirewallPortFilter'
    )) { throw "Unmocked command in firewall policy: $command" }
}
# Only load the decision function. Never invoke the OS adapter or import NetSecurity.
. ([scriptblock]::Create($logic.Extent.Text))

$program = 'D:\Program Files\YQdesk\yq-service.exe'
$fixture = @{
    Rule = @{
        Name = 'YQdesk-ManagedService-LAN-UDP-v4'
        DisplayName = 'YQdesk Managed Service LAN UDP (IPv4)'
        Group = 'YQdesk {8F6E1C2A-3D49-4B8F-9A71-7E2D4C1B9F03}'
        Direction = 'Inbound'; Action = 'Allow'; Enabled = 'True'; Profile = 6; EdgeTraversalPolicy = 'Block'
    }
    App = @{ Program = $program }
    Port = @{ Protocol = 'UDP'; LocalPort = 'Any'; RemotePort = 'Any' }
    Address = @{ LocalAddress = 'Any'; RemoteAddress = @('LocalSubnet4') }
    Rules = @()
    Writes = 0
}
function Get-NetFirewallRule($PolicyStore) {
    if ($PolicyStore -ne 'PersistentStore') { throw 'Unexpected policy store.' }
    $fixture.Rules
}
function Get-NetFirewallApplicationFilter($AssociatedNetFirewallRule) { $fixture.App }
function Get-NetFirewallAddressFilter($AssociatedNetFirewallRule) { $fixture.Address }
function Get-NetFirewallPortFilter($AssociatedNetFirewallRule) { $fixture.Port }
function New-NetFirewallRule($PolicyStore, $Name, $DisplayName, $Group, $Program, $Direction, $Action,
    $Enabled, $Protocol, $Profile, $RemoteAddress, $EdgeTraversalPolicy) {
    $fixture.Writes++
    if ($args.Count -or $PolicyStore -ne 'PersistentStore' -or $Program -ne $fixture.App.Program -or
        $Protocol -ne 'UDP' -or ($Profile -join ',') -ne 'Private,Public' -or
        [string]$RemoteAddress -ne 'LocalSubnet4') { throw 'Unsafe rule scope.' }
    foreach ($key in @('Name','DisplayName','Group','Direction','Action','Enabled','EdgeTraversalPolicy')) {
        if ($PSBoundParameters[$key] -ne $fixture.Rule[$key]) { throw "Unexpected $key" }
    }
    $fixture.Rules = @($fixture.Rule)
}
function Remove-NetFirewallRule($InputObject, $Confirm) {
    $fixture.Writes++
    if ($args.Count -or $Confirm -ne $false -or ![object]::ReferenceEquals($fixture.Rule, $InputObject)) {
        throw 'Must remove only the verified rule object.'
    }
    $fixture.Rules = @()
}
function Test-Decision($Mode, $Managed, $ExpectedWrites, $ExpectedError = '') {
    $Enable = $Mode -eq 'Enable'
    $Remove = $Mode -eq 'Remove'
    $fixture.Writes = 0
    $message = ''
    try { Invoke-YqdeskLanRule $program $Managed | Out-Null }
    catch { $message = $_.Exception.Message }
    if ($fixture.Writes -ne $ExpectedWrites -or ($ExpectedError -and !$message.Contains($ExpectedError)) -or
        (!$ExpectedError -and $message)) { throw "$Mode (managed=$Managed) writes=$($fixture.Writes) error=$message" }
}
Test-Decision Status $false 0
Test-Decision Enable $false 0 'Install or repair'
Test-Decision Remove $false 0
Test-Decision Enable $true 1
Test-Decision Status $true 0
Test-Decision Enable $true 0
$fixture.App.Program = '%ProgramFiles%\YQdesk\yq-service.exe'
Test-Decision Enable $true 0
$fixture.App.Program = $program
foreach ($case in @(
    @('Rule', 'DisplayName', 'Personal allow'), @('Rule', 'Group', 'Other'),
    @('Rule', 'Enabled', 'False'), @('Rule', 'Action', 'Block'), @('Rule', 'Direction', 'Outbound'),
    @('Rule', 'Profile', 7), @('Rule', 'EdgeTraversalPolicy', 'Allow'),
    @('App', 'Program', 'C:\Other\yq-service.exe'), @('Port', 'Protocol', 'TCP'),
    @('Port', 'LocalPort', '9001'), @('Address', 'RemoteAddress', 'Any'),
    @('Address', 'RemoteAddress', @('LocalSubnet4', 'LocalSubnet6'))
)) {
    $filter, $key, $replacement = $case
    $original = $fixture[$filter][$key]
    $fixture[$filter][$key] = $replacement
    Test-Decision Enable $true 0 'No changes made'
    Test-Decision Remove $false 0 'No changes made'
    $fixture[$filter][$key] = $original
}
$fixture.Rules = @($fixture.Rule, $fixture.Rule)
Test-Decision Remove $false 0 'Multiple matching'
$fixture.Rules = @(@{ Name = 'User rule' }, $fixture.Rule)
Test-Decision Remove $false 1
Test-Decision Remove $false 0
Write-Output 'PASS isolated YQdesk LAN firewall decisions'
