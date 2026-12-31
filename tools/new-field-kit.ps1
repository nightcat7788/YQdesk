#Requires -Version 7.2
# Build an offline test kit, without starting any packaged executable.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$PackageDir,
    [string]$OutputDir = (Join-Path $PSScriptRoot '../dist'),
    [switch]$FixtureOnly
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
. (Join-Path $root 'packaging/windows/test-package-common.ps1')
$package = Read-LocalPackage $PackageDir
$name = 'YQdesk-0.5.0-rc2-rc3-field.zip'
if ($FixtureOnly) {
    if ($PSBoundParameters.ContainsKey('OutputDir')) { throw 'Fixture output is isolated.' }
    $OutputDir = Join-Path $root 'dist/rc23-qa/field-fixture'
    $name = 'FIXTURE-ONLY.zip'
} elseif ($package.Build -notmatch '^0\.5\.0\+\d+$' -or [version]$package.Build.Replace('+','.') -lt [version]'0.5.0.24') {
    throw 'Blocked build. Field tests require 0.5.0+24 or later in the 0.5.0 series.'
}
Assert-LabGnbPayload $package
$components = Get-Content -LiteralPath (Join-Path $root 'packaging/windows/gnb-win64.json') -Raw |
    ConvertFrom-Json -AsHashtable

# Allowlist only. Never copy the candidate directory, network configuration,
# observations, shell history or the contents of a previous test run.
$files = [ordered]@{}
foreach ($path in 'LICENSE','tools/test-gnb-pair.ps1','tools/compare-gnb-pair.ps1','tools/test-gnb-pair-macos.py','tools/check_gnb_udp.py') {
    $files[$path] = [IO.File]::ReadAllBytes((Join-Path $root $path))
}
$files['README.zh-CN.md'] = [IO.File]::ReadAllBytes((Join-Path $root 'docs/review-0.5/rc2-rc3-field.zh-CN.md'))
$build = [ordered]@{
    build = $package.Build
    gnbVersion = $components.opengnb.version
    gnbProtocol = $components.opengnb.protocol
    gnbSHA256 = $components.files['gnb.exe']
    gnbCtlSHA256 = $components.files['gnb_ctl.exe']
    fixtureOnly = $FixtureOnly.IsPresent
    installerSHA256 = $package.Hash
    portableSHA256 = $package.PortableHash
}
$files['candidate.json'] = [Text.Encoding]::UTF8.GetBytes(($build | ConvertTo-Json) + "`n")

# UTF-8 with BOM so desktop Excel recognises the Chinese column names.
$forms = [ordered]@{
    'udp-events.csv' = 'time_ms,event,source,src_port,target,dst_port'
    'network.csv' = '构建,模式,启动方式,阶段,相对秒,新增UDP五元组每秒,未响应UDP数,连接跟踪已用,容量,丢包率,目录注册,同网设备连通,连续端口异常,单节点重试,整机重试,退避与停止,异常码,判定'
    'sessions.csv' = '构建,被控系统,网络类别,异地已核对,策略,轮次,预期线路与权限,配对编号,两端服务报告,实际线路,首帧毫秒,首次输入毫秒,只读与授权,文件校验,终端,重连身份与释放按键,公网及中继会话数,异常码,判定'
    'performance.csv' = '构建,线路,场景,配对序号,先后顺序,分辨率与帧率,编码器,码率上限,帧间隔P99毫秒,输入P95毫秒,最长停顿毫秒,有效帧数,吞吐Mbps,传输秒,文件校验,判定'
    'resources.csv' = '构建,阶段,进程类别,首次可操作毫秒,私有内存MiB,显存MiB,线程数,异常码,判定'
}
foreach ($form in $forms.Keys) {
    $files[$form] = [Text.Encoding]::UTF8.GetBytes("`u{FEFF}$($forms[$form])`r`n")
}
$sums = foreach ($path in $files.Keys) {
    $hash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($files[$path]))
    "$($hash.ToLowerInvariant())  $path"
}
$files['SHA256SUMS.txt'] = [Text.Encoding]::UTF8.GetBytes(($sums -join "`n") + "`n")

$directory = [IO.Directory]::CreateDirectory([IO.Path]::GetFullPath($OutputDir, $PWD.Path))
$output = Join-Path $directory.FullName $name
if (Test-Path -LiteralPath "$output.sha256") { throw 'Checksum already exists. Use a new output directory.' }
$archive = [IO.Compression.ZipFile]::Open($output, [IO.Compression.ZipArchiveMode]::Create)
try {
    foreach ($path in $files.Keys) {
        $entry = $archive.CreateEntry($path)
        $entry.LastWriteTime = [DateTimeOffset]::UnixEpoch.AddYears(10)
        $stream = $entry.Open()
        try { $stream.Write($files[$path], 0, $files[$path].Length) } finally { $stream.Dispose() }
    }
} finally { $archive.Dispose() }
$digest = (Get-FileHash -LiteralPath $output -Algorithm SHA256).Hash.ToLowerInvariant()
$sidecar = [IO.File]::Open("$output.sha256", 'CreateNew', 'Write')
try { $sidecar.Write([Text.Encoding]::UTF8.GetBytes("$digest  $name`n")) } finally { $sidecar.Dispose() }
Write-Output "$digest  $output"
