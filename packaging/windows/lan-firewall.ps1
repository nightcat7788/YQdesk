# Run in 64-bit Windows PowerShell. Without switches this only reports status.
# Setup embeds these lines verbatim in a quoted command. Keep them ASCII and
# use single-quoted strings so the standalone and embedded versions agree.
[CmdletBinding(DefaultParameterSetName = 'Status')]
param(
    [Parameter(ParameterSetName = 'Add')][switch] $Enable,
    [Parameter(ParameterSetName = 'Delete')][switch] $Remove
)
$ErrorActionPreference = 'Stop'

function Invoke-YqdeskLanRule([string] $Program, [bool] $Managed) {
    $name = 'YQdesk-ManagedService-LAN-UDP-v4'
    $display = 'YQdesk Managed Service LAN UDP (IPv4)'
    $group = 'YQdesk {8F6E1C2A-3D49-4B8F-9A71-7E2D4C1B9F03}'
    if ($Enable -and !$Managed) { throw 'Install or repair the managed YQdeskService first.' }

    # Query only local policy. Never rewrite disabled rules, blocks or GPOs.
    $rules = @(Get-NetFirewallRule -PolicyStore PersistentStore | Where-Object Name -eq $name)
    if ($rules.Count -gt 1) { throw 'Multiple matching rules found. No changes made.' }
    if (!$rules.Count) {
        if ($Enable) {
            New-NetFirewallRule -PolicyStore PersistentStore -Name $name -DisplayName $display -Group $group -Program $Program -Direction Inbound -Action Allow -Enabled True -Protocol UDP -Profile Private,Public -RemoteAddress LocalSubnet4 -EdgeTraversalPolicy Block | Out-Null
            'Added the local IPv4 subnet UDP rule. Windows and organization policies still apply.'
        } elseif (!$Remove) {
            'Managed YQdeskService: {0}. YQdesk LAN rule: absent.' -f $Managed
        }
        return
    }

    $rule = $rules[0]
    $app = Get-NetFirewallApplicationFilter -AssociatedNetFirewallRule $rule
    $port = Get-NetFirewallPortFilter -AssociatedNetFirewallRule $rule
    $address = Get-NetFirewallAddressFilter -AssociatedNetFirewallRule $rule
    if ($rule.Group -ne $group -or $rule.DisplayName -ne $display -or
        [string]$rule.Enabled -ne 'True' -or [string]$rule.Action -ne 'Allow' -or
        [string]$rule.Direction -ne 'Inbound' -or [int]$rule.Profile -ne 6 -or
        [string]$rule.EdgeTraversalPolicy -ne 'Block' -or
        $app.Program -notin @($Program, '%ProgramFiles%\YQdesk\yq-service.exe') -or
        [string]$port.Protocol -notin @('UDP','17') -or
        [string]$port.LocalPort -ne 'Any' -or [string]$port.RemotePort -ne 'Any' -or
        [string]$address.LocalAddress -ne 'Any' -or [string]$address.RemoteAddress -ne 'LocalSubnet4') {
        throw 'Existing LAN rule is disabled, modified or unrelated. No changes made.'
    }
    if ($Remove) {
        Remove-NetFirewallRule -InputObject $rule -Confirm:$false
        'Removed the YQdesk LAN rule.'
    } else {
        'Managed YQdeskService: {0}. YQdesk LAN rule: enabled for local IPv4 subnets on Private and Public networks.' -f $Managed
    }
}

if (![Environment]::Is64BitProcess) { throw 'Use 64-bit Windows PowerShell.' }
if ($Enable -or $Remove) {
    $user = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
    if (!$user.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'Run as administrator to change the YQdesk LAN rule.'
    }
}
$system = [Environment]::SystemDirectory
Import-Module (Join-Path $system 'WindowsPowerShell\v1.0\Modules\NetSecurity\NetSecurity.psd1')
$program = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'YQdesk\yq-service.exe'
$image = [Microsoft.Win32.Registry]::GetValue('HKEY_LOCAL_MACHINE\SYSTEM\CurrentControlSet\Services\YQdeskService', 'ImagePath', $null)
$managed = $image -in @(($program + ' --service'), ([char]34 + $program + [char]34 + ' --service')) -and [IO.File]::Exists($program)
if ($Enable -and $managed) {
    foreach ($path in @($program, [IO.Path]::GetDirectoryName($program))) {
        if ([IO.File]::GetAttributes($path) -band [IO.FileAttributes]::ReparsePoint) {
            throw 'The service path is redirected. No changes made.'
        }
    }
}
Invoke-YqdeskLanRule $program $managed
