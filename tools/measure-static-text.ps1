# Run with pwsh on Windows. Writes a synthetic glyph atlas and per-pass CSV.
[CmdletBinding()]
param(
    [ValidateRange(1, 64)]
    [int] $Pairs = 1,
    [switch] $HdText,
    [ValidateSet('Primary','Similar','Dark')]
    [string] $GlyphSet = 'Primary',
    [ValidateSet('H264','Hevc','Av1', IgnoreCase = $false)]
    [string] $Codec = 'H264',
    [switch] $Release
)

$ErrorActionPreference = 'Stop'
$oldGlyphs = $env:YQ_STATIC_GLYPHS
$oldPairs = $env:YQ_STATIC_PAIRS
$oldFilter = $env:YQ_STATIC_HD_TEXT
$oldCodec = $env:YQ_STATIC_CODEC
$oldCmake = $env:CMAKE_POLICY_VERSION_MINIMUM
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    Add-Type -AssemblyName System.Drawing
    $output = if ($HdText) { 'static36' } else { 'static35' }
    if ($Codec -ne 'H264') { $output += "-$Codec" }
    $chars = '中田申甲由日目白高亮清静动视端屏HNMKQO0I1l8BS5EA'
    if ($GlyphSet -eq 'Similar') {
        $output += '-similar'
        $chars = '人入八大太天夫未末土士干千王玉主acdeghijmnpruvxy'
    } elseif ($GlyphSet -eq 'Dark') {
        $output += '-dark'
        $chars = '远程会议网络状态连接文件系统服务234679CFGPTRUVWZ'
    }
    $dir = New-Item -ItemType Directory -Force -Path "dist/research/$output"
    $atlas = [System.Drawing.Bitmap]::new(20, 20)
    $g = [System.Drawing.Graphics]::FromImage($atlas)
    $g.TextRenderingHint = 'AntiAliasGridFit'
    $format = [System.Drawing.StringFormat]::new()
    $format.Alignment = $format.LineAlignment = 'Center'
    $bytes = [System.Collections.Generic.List[byte]]::new()
    foreach ($px in 12, 14) {
        $font = [System.Drawing.Font]::new('Microsoft YaHei', $px, [System.Drawing.GraphicsUnit]::Pixel)
        foreach ($ch in $chars.ToCharArray()) {
            $g.Clear([System.Drawing.Color]::White)
            $g.DrawString([string]$ch, $font, [System.Drawing.Brushes]::Black, 10, 10, $format)
            for ($y = 0; $y -lt 20; ++$y) {
                for ($x = 0; $x -lt 20; ++$x) {
                    $gray = $atlas.GetPixel($x, $y).R
                    if ($GlyphSet -eq 'Dark') { $gray = 255 - $gray }
                    $bytes.Add($gray)
                }
            }
        }
        $font.Dispose()
    }
    $format.Dispose()
    $g.Dispose()
    $atlas.Dispose()
    $file = Join-Path $dir.FullName 'glyphs.bin'
    [System.IO.File]::WriteAllBytes($file, $bytes.ToArray())
    $env:YQ_STATIC_GLYPHS = $file
    $env:YQ_STATIC_PAIRS = [string]$Pairs
    $env:YQ_STATIC_HD_TEXT = if ($HdText) { '1' } else { $null }
    $env:YQ_STATIC_CODEC = $Codec
    if (!$oldCmake) { $env:CMAKE_POLICY_VERSION_MINIMUM = '3.5' }
    $options = @('test', '--locked', '-p', 'yq-platform-windows', '--test', 'static_text')
    if ($Release) { $options += '--release' }
    cargo @options -- --ignored --nocapture | Tee-Object -Variable report
    if ($LASTEXITCODE -ne 0) { throw 'Static text measurement failed' }
    $csv = Join-Path $dir.FullName 'static-text.csv'
    $rows = $report | Where-Object { $_.StartsWith('text,') } | ForEach-Object { $_.Substring(5) }
    $runs = $rows | ConvertFrom-Csv | Where-Object { $_.pass -eq '0' }
    $perPair = if ($HdText) { 24 } else { 16 }
    if ($runs.Count -ne $perPair * $Pairs) { throw "Incomplete measurements, got $($runs.Count) runs" }
    $rows | Set-Content -Encoding UTF8 -LiteralPath $csv
    Write-Output "Per-pass measurements saved to $csv"
} finally {
    $env:YQ_STATIC_GLYPHS = $oldGlyphs
    $env:YQ_STATIC_PAIRS = $oldPairs
    $env:YQ_STATIC_HD_TEXT = $oldFilter
    $env:YQ_STATIC_CODEC = $oldCodec
    $env:CMAKE_POLICY_VERSION_MINIMUM = $oldCmake
    Pop-Location
}
