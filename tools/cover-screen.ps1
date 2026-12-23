# Shows a static, topmost, full-screen window for a few seconds so the
# desktop has no animated content, then closes by itself. Used only to give
# `dxgi_returns_none_on_static_screen` a truly still screen. ASCII only
# (no BOM; PowerShell 5.1 reads it under the system code page).
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing

$form = New-Object System.Windows.Forms.Form
$form.FormBorderStyle = 'None'
$form.StartPosition = 'Manual'
$form.Bounds = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
$form.TopMost = $true
$form.ShowInTaskbar = $false
$form.BackColor = [System.Drawing.Color]::FromArgb(32, 32, 32)

$label = New-Object System.Windows.Forms.Label
$label.Text = "Static-screen capture test in progress.`r`n`r`nThis window closes by itself in a few seconds."
$label.AutoSize = $false
$label.Dock = 'Fill'
$label.TextAlign = 'MiddleCenter'
$label.Font = New-Object System.Drawing.Font('Segoe UI', 14)
$label.ForeColor = [System.Drawing.Color]::White
$form.Controls.Add($label)

$timer = New-Object System.Windows.Forms.Timer
$timer.Interval = 9000
$timer.Add_Tick({ $form.Close() })
$form.Add_Shown({ $timer.Start() })
[System.Windows.Forms.Application]::Run($form)
