# switch-network.ps1 — Task 14 Step 5 helper (iroh 换网探测).
#
# Disables the wired (802.3) network adapter for a few seconds and
# re-enables it, so a QUIC connection running at that moment has to migrate
# to a new path (iroh re-finds a path on its own). The probe controller
# measures the resulting message gaps (scenarios/switch.rs).
#
# Requirements:
#   - Administrator rights (Disable-NetAdapter needs elevation).
#   - Run it from a SECOND terminal while the probe's `switch` run is in
#     progress; the plan's run starts it at second 20 of a 60 s run.
#
# Safety:
#   - The adapter is ALWAYS re-enabled afterwards — on success, and in the
#     catch path if anything fails. If even the re-enable fails, the script
#     prints the manual restore command and exits non-zero.
#   - EXCEPTION — a hard kill during the outage window (the elevated terminal
#     is closed outright, `taskkill /F`, power loss): PowerShell cannot run
#     the `finally` block then, so the adapter STAYS DISABLED. The script
#     prints the exact recovery command right before it disables anything;
#     run it in any elevated terminal, then check `Get-NetAdapter` until the
#     adapter shows Status "Up":
#       Enable-NetAdapter -Name '<adapter name>'
#   - NEVER run this over the adapter being disabled (e.g. RDP/SSH on the
#     wired NIC): you will cut your own session. This machine's probe runs
#     are same-machine (both endpoints local), so both endpoints switch
#     paths together — see the conclusions document for what that means.
#
# Example (elevated terminal):
#   powershell -ExecutionPolicy Bypass -File tools\switch-network.ps1
#   powershell -ExecutionPolicy Bypass -File tools\switch-network.ps1 -AdapterName "以太网" -OffSeconds 8

param(
    # Wired adapter to toggle. Empty = auto-pick the first 'Up' physical
    # 802.3 adapter.
    [string]$AdapterName = "",

    # How long the adapter stays disabled.
    [int]$OffSeconds = 8
)

$ErrorActionPreference = "Stop"

# --- Administrator check ----------------------------------------------------
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = New-Object Security.Principal.WindowsPrincipal($identity)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Write-Host "ERROR: this script needs administrator rights (Disable-NetAdapter requires elevation)." -ForegroundColor Red
    Write-Host "Run it from an elevated PowerShell terminal."
    exit 1
}

# --- Pick the wired adapter -------------------------------------------------
if ($AdapterName -eq "") {
    $adapter = Get-NetAdapter -Physical -ErrorAction SilentlyContinue |
        Where-Object { $_.MediaType -eq "802.3" -and $_.Status -eq "Up" } |
        Select-Object -First 1
    if (-not $adapter) {
        Write-Host "ERROR: no 'Up' wired (802.3) physical adapter found." -ForegroundColor Red
        Write-Host "Pass it explicitly: -AdapterName <name>  (see: Get-NetAdapter)"
        exit 1
    }
}
else {
    $adapter = Get-NetAdapter -Name $AdapterName -ErrorAction SilentlyContinue
    if (-not $adapter) {
        Write-Host "ERROR: adapter '$AdapterName' not found (see: Get-NetAdapter)." -ForegroundColor Red
        exit 1
    }
    if ($adapter.Status -ne "Up") {
        Write-Host "WARNING: adapter '$($adapter.Name)' is not Up (status: $($adapter.Status)); continuing anyway." -ForegroundColor Yellow
    }
}

$name = $adapter.Name
Write-Host "Target adapter : '$name' ($($adapter.InterfaceDescription))"
Write-Host "Plan           : disable -> wait $OffSeconds s -> re-enable"
Write-Host "THIS TOUCHES THE MACHINE'S NETWORK. Press Ctrl+C within 5 s to abort..."
Start-Sleep -Seconds 5

# Re-enable helper, used on the success path, the error path and the
# finally safety net.
function Restore-Adapter {
    Enable-NetAdapter -Name $name -Confirm:$false
    Write-Host "Adapter '$name' re-enabled." -ForegroundColor Green
}

# Tracks whether the adapter is verifiably re-enabled. `catch` below does
# NOT run on Ctrl+C (PowerShell only runs the `finally` block then), so the
# finally block uses this flag to re-enable no matter how we exit.
$enabled = $false

try {
    # A hard kill during the outage below cannot run the finally block, so
    # name the manual recovery command before the adapter goes down. Plain
    # ASCII on purpose: this file has no BOM, and PowerShell 5.1 would
    # mis-decode non-ASCII string literals under this system's GBK codepage.
    Write-Host "Recovery command (if this script is force-closed during the outage): Enable-NetAdapter -Name '$name'"
    Disable-NetAdapter -Name $name -Confirm:$false
    Write-Host "Adapter '$name' disabled; waiting $OffSeconds s..."
    Start-Sleep -Seconds $OffSeconds
    Restore-Adapter
    $enabled = $true
}
catch {
    Write-Host "ERROR during switch: $_" -ForegroundColor Red
    Write-Host "Restoring adapter state..."
    try {
        Restore-Adapter
        $enabled = $true
    }
    catch {
        Write-Host "Restore attempt in catch failed: $_" -ForegroundColor Yellow
    }
    if (-not $enabled) {
        Write-Host "RE-ENABLE FAILED for '$name': $_" -ForegroundColor Red
        Write-Host "Restore it manually with:"
        Write-Host "  Enable-NetAdapter -Name '$name'"
    }
    exit 1
}
finally {
    # The safety net: runs on every exit path INCLUDING Ctrl+C and `exit`
    # inside catch (the catch block above does not run for Ctrl+C). If the
    # adapter was not verifiably re-enabled, try once more; if that fails
    # too, print the manual restore command and fail loudly.
    if (-not $enabled) {
        Write-Host "Finally block: adapter may still be disabled; re-enabling now..."
        try {
            Restore-Adapter
        }
        catch {
            Write-Host "RE-ENABLE FAILED for '$name': $_" -ForegroundColor Red
            Write-Host "Restore it manually with:"
            Write-Host "  Enable-NetAdapter -Name '$name'"
            exit 1
        }
    }
}

Write-Host "Done: adapter '$name' toggled off for $OffSeconds s and restored."
exit 0
