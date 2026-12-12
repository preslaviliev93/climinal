# Embeds docs/TASKS.md into docs/progress.html so the page works when opened straight from disk.
# Usage:  powershell -ExecutionPolicy Bypass -File scripts/update-progress.ps1
param(
    [string]$Root = (Split-Path -Parent $PSScriptRoot)
)
$ErrorActionPreference = 'Stop'

$tasksPath = Join-Path $Root 'docs/TASKS.md'
$htmlPath  = Join-Path $Root 'docs/progress.html'
$utf8      = New-Object System.Text.UTF8Encoding $false

$md   = [IO.File]::ReadAllText($tasksPath, $utf8)
$html = [IO.File]::ReadAllText($htmlPath, $utf8)

function ConvertTo-JsString([string]$s) {
    $sb = New-Object System.Text.StringBuilder
    [void]$sb.Append('"')
    foreach ($ch in $s.ToCharArray()) {
        switch ($ch) {
            '"'  { [void]$sb.Append('\"') }
            '\'  { [void]$sb.Append('\\') }
            "`n" { [void]$sb.Append('\n') }
            "`r" { }
            "`t" { [void]$sb.Append('\t') }
            '<'  { [void]$sb.Append('<') }   # never lets "</script>" appear in the page
            '>'  { [void]$sb.Append('>') }
            default {
                $code = [int]$ch
                if ($code -lt 0x20 -or $code -eq 0x2028 -or $code -eq 0x2029) {
                    [void]$sb.Append(('\u{0:x4}' -f $code))
                } else {
                    [void]$sb.Append($ch)
                }
            }
        }
    }
    [void]$sb.Append('"')
    $sb.ToString()
}

$begin = '/*TASKS_MD:BEGIN*/'
$end   = '/*TASKS_MD:END*/'
$i = $html.IndexOf($begin)
$j = $html.IndexOf($end)
if ($i -lt 0 -or $j -lt $i) { throw "Markers not found in $htmlPath" }

$stamp   = (Get-Date).ToString('yyyy-MM-dd HH:mm')
$payload = 'window.TASKS_MD = ' + (ConvertTo-JsString $md) + ';window.TASKS_GENERATED = "' + $stamp + '";'
$out     = $html.Substring(0, $i + $begin.Length) + $payload + $html.Substring($j)

[IO.File]::WriteAllText($htmlPath, $out, $utf8)
Write-Host "progress.html updated from TASKS.md ($stamp)"
