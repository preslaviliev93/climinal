param([string]$Out = "target\package\THIRD-PARTY-LICENSES.txt")
# Writes THIRD-PARTY-LICENSES.txt for the release: the fonts and icons inside climinal.exe, then
# every Rust crate that is compiled into climinal.exe or telnet.exe on Windows x64 (normal
# dependencies only: build scripts, proc macros' own build deps and dev-dependencies aren't
# shipped), each with its license texts as published in the crate. Identical texts are printed
# once, followed by the crates that use them.
# Needs only cargo (no extra tools); run by scripts\package.ps1.
# Usage: powershell -ExecutionPolicy Bypass -File scripts\licenses.ps1 [-Out <file>]
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot)

$json = (& cargo metadata --format-version 1 --filter-platform x86_64-pc-windows-msvc --locked) -join "`n"
if ($LASTEXITCODE -ne 0) { throw "cargo metadata failed" }
Add-Type -AssemblyName System.Web.Extensions
$serializer = New-Object System.Web.Script.Serialization.JavaScriptSerializer
$serializer.MaxJsonLength = [int]::MaxValue
$meta = $serializer.DeserializeObject($json)

$packages = @{}
foreach ($p in $meta['packages']) { $packages[$p['id']] = $p }
$nodes = @{}
foreach ($n in $meta['resolve']['nodes']) { $nodes[$n['id']] = $n }
$root = $meta['resolve']['root']

# Walk normal (non-build, non-dev) dependencies from climinal.
$shipped = @{}
$todo = New-Object System.Collections.Generic.Queue[string]
$todo.Enqueue($root)
while ($todo.Count -gt 0) {
    $id = $todo.Dequeue()
    foreach ($d in $nodes[$id]['deps']) {
        $normal = $false
        foreach ($k in $d['dep_kinds']) { if ($null -eq $k['kind']) { $normal = $true } }
        if ($normal -and -not $shipped.ContainsKey($d['pkg'])) {
            $shipped[$d['pkg']] = $true
            $todo.Enqueue($d['pkg'])
        }
    }
}
$shipped.Remove($root)

function Read-Text([string]$path) {
    $t = [IO.File]::ReadAllText($path).Replace("`r`n", "`n").Trim("`n", " ", "`t", [char]0xFEFF)
    return $t
}
$namePattern = '^(LICEN[CS]E|COPYING|COPYRIGHT|NOTICE|UNLICENSE)([-._].*)?$'

# Distinct license texts in first-seen order, each with the crates that carry it.
$texts = [ordered]@{}
function Add-Text([string]$text, [string]$who) {
    if (-not $texts.Contains($text)) { $texts[$text] = New-Object System.Collections.Generic.List[string] }
    $texts[$text].Add($who)
}
$rows = @()
$missing = @()
foreach ($id in $shipped.Keys) {
    $p = $packages[$id]
    $dir = Split-Path $p['manifest_path']
    $files = @(Get-ChildItem -LiteralPath $dir -File | Where-Object { $_.Name -match $namePattern } | Sort-Object Name)
    if ($p['license_file']) {
        $custom = Join-Path $dir $p['license_file']
        if ((Test-Path -LiteralPath $custom) -and -not ($files | Where-Object { $_.FullName -eq (Resolve-Path -LiteralPath $custom).Path })) {
            $files += Get-Item -LiteralPath $custom
        }
    }
    $license = if ($p['license']) { $p['license'] } elseif ($p['license_file']) { "see $($p['license_file'])" } else { "unknown" }
    $rows += [pscustomobject]@{ Name = $p['name']; Version = $p['version']; License = $license; Repo = $p['repository']; Files = $files.Count }
    if ($files.Count -eq 0) { $missing += $p }
    foreach ($f in $files) { Add-Text (Read-Text $f.FullName) "$($p['name']) $($p['version']) ($($f.Name))" }
}
$rows = $rows | Sort-Object Name, Version

# A crate published without its license file gets the standard text of each license it names:
# MIT with its authors as the copyright holders, the others as other crates ship them.
function Find-Standard([string]$spdx, [string]$filePattern, [string]$mustContain) {
    foreach ($id in $shipped.Keys) {
        $p = $packages[$id]
        if ($p['license'] -notmatch "(^|[ (/])$([regex]::Escape($spdx))($|[ )/])") { continue }
        $dir = Split-Path $p['manifest_path']
        foreach ($f in (Get-ChildItem -LiteralPath $dir -File | Where-Object { $_.Name -match $filePattern })) {
            $t = Read-Text $f.FullName
            if ($t.Contains($mustContain)) { return $t }
        }
    }
    throw "no crate ships the $spdx text any more: update scripts\licenses.ps1"
}
$standard = @{
    'Apache-2.0' = Find-Standard 'Apache-2.0' '^LICEN[CS]E[-.]APACHE' 'Apache License'
    'BSL-1.0' = Find-Standard 'BSL-1.0' $namePattern 'Boost Software License - Version 1.0'
}
$mit = @"
Permission is hereby granted, free of charge, to any person obtaining a copy of this software and
associated documentation files (the "Software"), to deal in the Software without restriction,
including without limitation the rights to use, copy, modify, merge, publish, distribute,
sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or
substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT
NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM,
DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT
OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
"@.Replace("`r`n", "`n").Trim()
foreach ($p in $missing) {
    $ids = @([regex]::Matches($p['license'], '[A-Za-z0-9][A-Za-z0-9.+-]*') | ForEach-Object { $_.Value } | Where-Object { $_ -notin 'OR', 'AND', 'WITH' } | Select-Object -Unique)
    foreach ($spdx in $ids) {
        $who = "$($p['name']) $($p['version']) (standard $spdx text; the crate is published without one)"
        if ($spdx -in 'OFL-1.1', 'Ubuntu-font-1.0') {
            continue   # the bundled fonts' own license files, printed in part 1
        } elseif ($spdx -eq 'MIT') {
            $authors = @($p['authors'] | ForEach-Object { ($_ -replace '\s*<[^>]*>', '').Trim() } | Where-Object { $_ })
            $holder = if ($authors.Count -gt 0) { $authors -join ', ' } else { "the $($p['name']) authors" }
            Add-Text "MIT License`n`nCopyright (c) $holder`n`n$mit" $who
        } elseif ($standard.ContainsKey($spdx)) {
            Add-Text $standard[$spdx] $who
        } else {
            throw "$($p['name']) has no license file and no standard text for $spdx is known: update scripts\licenses.ps1"
        }
    }
}

# Fonts and icons bundled in the exe. Their files come from the crates that carry them.
function Find-Package([string]$name) {
    foreach ($id in $shipped.Keys) { if ($packages[$id]['name'] -eq $name) { return Split-Path $packages[$id]['manifest_path'] } }
    throw "crate $name is not a dependency any more: update scripts\licenses.ps1"
}
$eguiFonts = Join-Path (Find-Package 'epaint_default_fonts') 'fonts'
$fonts = @(
    @{ What = 'JetBrains Mono NL (terminal font), https://www.jetbrains.com/lp/mono/'; License = 'SIL Open Font License 1.1'; File = 'assets\fonts\JetBrainsMono-OFL.txt' },
    @{ What = 'Ubuntu Light (user interface font, bundled by egui), https://design.ubuntu.com/font'; License = 'Ubuntu Font Licence 1.0'; File = Join-Path $eguiFonts 'UFL.txt' },
    @{ What = 'Hack (monospaced interface text, bundled by egui), https://sourcefoundry.org/hack/'; License = 'MIT and Bitstream Vera License'; File = Join-Path $eguiFonts 'Hack-Regular.txt' },
    @{ What = 'egui-icons (five logo glyphs from emoji-icon-font, bundled by egui), https://github.com/jslegers/emoji-icon-font'; License = 'MIT'; File = Join-Path $eguiFonts 'emoji-icon-font-mit-license.txt' },
    @{ What = 'Phosphor Icons (interface and bookmark icons, through the egui-phosphor crate), https://phosphoricons.com'; License = 'MIT'; File = $null
       # The font names its license by URL (phosphor-icons/homepage, LICENSE) and its holder as "Phosphor Icons".
       Text = "MIT License`n`nCopyright (c) Phosphor Icons`n`n$mit" }
)

$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$sb = New-Object System.Text.StringBuilder
function Line([string]$s = '') { [void]$sb.Append($s).Append("`r`n") }
$rule = '=' * 78
Line "Third-party software in climinal $version"
Line $rule
Line
Line "climinal itself is MIT-licensed (LICENSE.txt). It is built from the open-source fonts, icons"
Line "and Rust crates listed below, under their own licenses. The Linux shell, tools\busybox.exe,"
Line "is a separate program under the GNU GPL version 2: see tools\BUSYBOX-LICENSE.txt."
Line "conpty.dll and OpenConsole.exe are Microsoft's Windows Terminal console host, under the MIT"
Line "license: see CONPTY-LICENSE.txt."
Line
Line "The source code of every crate is available from crates.io"
Line "(https://crates.io/crates/<name>/<version>) and from the repositories listed in part 2. Where a"
Line "crate offers a choice of licenses (`"MIT OR Apache-2.0`"), climinal uses it under the first one."
Line
Line "1. Fonts and icons inside climinal.exe"
Line "2. Rust crates inside climinal.exe and telnet.exe ($($rows.Count))"
Line "3. License texts"
Line
Line $rule
Line "1. Fonts and icons inside climinal.exe"
Line $rule
foreach ($f in $fonts) {
    Line
    Line "$($f.What)"
    Line "License: $($f.License)"
    $text = if ($f.File) { Read-Text $f.File } else { $f.Text }
    Line
    Line ($text.Replace("`n", "`r`n"))
}
Line
Line $rule
Line "2. Rust crates inside climinal.exe and telnet.exe"
Line $rule
Line
foreach ($r in $rows) {
    $repo = if ($r.Repo) { "  $($r.Repo)" } else { '' }
    Line ("{0} {1}  [{2}]{3}" -f $r.Name, $r.Version, $r.License, $repo)
}
Line
Line $rule
Line "3. License texts (each text once, after the crates it comes from)"
Line $rule
foreach ($t in $texts.Keys) {
    Line
    Line ('-' * 78)
    foreach ($who in $texts[$t]) { Line $who }
    Line ('-' * 78)
    Line
    Line ($t.Replace("`n", "`r`n"))
}
$unknown = @($rows | Where-Object { $_.License -eq 'unknown' })
if ($unknown.Count -gt 0) { throw "crates without any license: " + (($unknown | ForEach-Object { $_.Name }) -join ', ') }

$dir = Split-Path $Out
if ($dir) { New-Item -ItemType Directory -Force $dir | Out-Null }
$full = if ([IO.Path]::IsPathRooted($Out)) { $Out } else { Join-Path (Get-Location) $Out }
[IO.File]::WriteAllText($full, $sb.ToString(), (New-Object System.Text.UTF8Encoding $false))
"{0}: {1} crates, {2} distinct license texts; standard texts added for {3} crates without a license file" -f $Out, $rows.Count, $texts.Count, $missing.Count
