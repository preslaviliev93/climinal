param([switch]$SkipBuild, [switch]$ZipOnly)
# Builds the release, the portable zip and the installer into target\package, the same way CI
# does (T9.6):
#   climinal-X.Y.Z-portable.zip (+ .sha256), climinal-X.Y.Z-setup.exe (+ .sha256), and
#   busybox-w32-<release>.tgz, the Linux shell's source code, published with each release (GPL v2)
# The zip holds:
#   climinal-X.Y.Z-portable\
#     climinal.exe, telnet.exe, climinal.portable, README.txt, LICENSE.txt, THIRD-PARTY-LICENSES.txt
#     conpty.dll, OpenConsole.exe, CONPTY-LICENSE.txt (Windows Terminal's console host)
#     tools\busybox.exe, tools\climinal-profile.sh, tools\BUSYBOX-LICENSE.txt
# The installer (installer\climinal.iss) installs the same files minus the portable marker and
# README. The version comes from Cargo.toml. Needs tools\busybox.exe (scripts\fetch-tools.ps1)
# and, unless -ZipOnly, Inno Setup 6.6+ (winget install JRSoftware.InnoSetup; or set ISCC).
#
# Code signing: set CLIMINAL_SIGN_CERT to a certificate's SHA-1 thumbprint (in the user's or the
# machine's certificate store) or to a .pfx file (password in CLIMINAL_SIGN_PASSWORD). The exes,
# setup.exe and its uninstaller are then signed with signtool (CLIMINAL_SIGNTOOL, PATH or the
# Windows SDK), timestamped by CLIMINAL_SIGN_TIMESTAMP (default DigiCert's server).
# Usage: powershell -ExecutionPolicy Bypass -File scripts\package.ps1 [-SkipBuild] [-ZipOnly]
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot
Set-Location $repo

$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
if (-not (Test-Path tools\busybox.exe)) { throw "tools\busybox.exe is missing: run scripts\fetch-tools.ps1 first" }
$busybox = (Get-Content tools\busybox.version -Raw).Trim()
if ($busybox -notmatch '^FRP-\d+-g([0-9a-f]+)$') { throw "tools\busybox.version holds '$busybox', expected FRP-<n>-g<commit>" }
$busyboxCommit = $Matches[1]
$busyboxSource = "tools\busybox-w32-$busybox.tgz"
if (-not (Test-Path $busyboxSource)) { throw "$busyboxSource is missing: run scripts\fetch-tools.ps1" }
foreach ($f in 'tools\conpty.dll', 'tools\OpenConsole.exe', 'tools\conpty.version') {
    if (-not (Test-Path $f)) { throw "$f is missing: run scripts\fetch-tools.ps1" }
}
$conptyVersion = (Get-Content tools\conpty.version -Raw).Trim()

if (-not $SkipBuild) {
    & cargo build --release --locked
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
}
$exe = 'target\release\climinal.exe'
$telnet = 'target\release\telnet.exe'
foreach ($f in $exe, $telnet) {
    if (-not (Test-Path $f)) { throw "$f is missing" }
    # A clean Windows has no Visual C++ runtime: the C runtime must be linked in (.cargo\config.toml).
    $bytes = [IO.File]::ReadAllBytes((Resolve-Path $f))
    if ([Text.Encoding]::ASCII.GetString($bytes).IndexOf('VCRUNTIME140', [StringComparison]::OrdinalIgnoreCase) -ge 0) {
        throw "$f needs VCRUNTIME140.dll: build with the static C runtime (.cargo\config.toml)"
    }
}

$name = "climinal-$version-portable"
$out = Join-Path $repo 'target\package'
$stage = Join-Path $out $name
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force (Join-Path $stage 'tools') | Out-Null

$utf8 = New-Object System.Text.UTF8Encoding $false
function Write-Crlf([string]$path, [string]$text) {
    $text = $text.Replace("`r`n", "`n").Replace("`n", "`r`n")
    [IO.File]::WriteAllText($path, $text, $utf8)
}

Copy-Item $exe, $telnet $stage
# Windows Terminal's console host, loaded instead of Windows' own (portable-pty looks for
# conpty.dll beside the exe). Shipped only with Microsoft's signature intact.
foreach ($f in 'conpty.dll', 'OpenConsole.exe') {
    $sig = Get-AuthenticodeSignature (Join-Path 'tools' $f)
    if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notmatch '^CN=Microsoft Corporation,') {
        throw "tools\$f does not carry a valid Microsoft signature ($($sig.Status))"
    }
    Copy-Item (Join-Path 'tools' $f) $stage
}

# Signing, when a certificate is configured. Unsigned builds work, but SmartScreen warns about
# them until they have a download reputation.
$signTool = $null
if ($env:CLIMINAL_SIGN_CERT) {
    $signTool = $env:CLIMINAL_SIGNTOOL
    if (-not $signTool) { $signTool = (Get-Command signtool.exe -ErrorAction SilentlyContinue).Source }
    if (-not $signTool) {
        $signTool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" -ErrorAction SilentlyContinue |
            Sort-Object FullName | Select-Object -Last 1 -ExpandProperty FullName
    }
    if (-not $signTool) { throw "CLIMINAL_SIGN_CERT is set but signtool.exe was not found (set CLIMINAL_SIGNTOOL)" }
    $timestamp = if ($env:CLIMINAL_SIGN_TIMESTAMP) { $env:CLIMINAL_SIGN_TIMESTAMP } else { 'http://timestamp.digicert.com' }
    $certArgs = if (Test-Path $env:CLIMINAL_SIGN_CERT) {
        @('/f', $env:CLIMINAL_SIGN_CERT) + $(if ($env:CLIMINAL_SIGN_PASSWORD) { @('/p', $env:CLIMINAL_SIGN_PASSWORD) } else { @() })
    } else {
        @('/sha1', $env:CLIMINAL_SIGN_CERT)
    }
    $signArgs = @('sign') + $certArgs + @('/fd', 'sha256', '/tr', $timestamp, '/td', 'sha256', '/d', 'climinal')
    foreach ($f in 'climinal.exe', 'telnet.exe') {
        & $signTool @signArgs (Join-Path $stage $f)
        if ($LASTEXITCODE -ne 0) { throw "signing $f failed" }
    }
}
Copy-Item tools\busybox.exe, tools\climinal-profile.sh (Join-Path $stage 'tools')
Write-Crlf (Join-Path $stage 'climinal.portable') "This file keeps climinal's settings, bookmarks, vault and logs in the data folder next to`ncliminal.exe. Delete it to use %APPDATA%\climinal instead.`n"
Write-Crlf (Join-Path $stage 'LICENSE.txt') ([IO.File]::ReadAllText((Join-Path $repo 'LICENSE')))
Write-Crlf (Join-Path $stage 'CONPTY-LICENSE.txt') ([IO.File]::ReadAllText((Join-Path $repo 'packaging\CONPTY-LICENSE.txt')).Replace('{CONPTY_VERSION}', $conptyVersion))

$readme = [IO.File]::ReadAllText((Join-Path $repo 'packaging\README.txt')).Replace('{VERSION}', $version).Replace("`r`n", "`n").Split("`n")
$readme[1] = '=' * $readme[0].Length
Write-Crlf (Join-Path $stage 'README.txt') ($readme -join "`n")

$gpl = [IO.File]::ReadAllText((Join-Path $repo 'packaging\GPL-2.0.txt'))
$notice = @"
busybox-w32 $busybox (tools\busybox.exe, the 64-bit Unicode build "busybox-w64u")
https://frippery.org/busybox/

BusyBox is free software under the GNU General Public License, version 2, printed below.
climinal runs it as a separate program and ships it unmodified.

The complete source code of this exact version is published with every climinal release, as
busybox-w32-$busybox.tgz next to the downloads, and at:
  https://frippery.org/files/busybox/busybox-w32-$busybox.tgz
  https://github.com/rmyorston/busybox-w32/tree/$busyboxCommit  (git commit $busyboxCommit)

================================================================================

"@
Write-Crlf (Join-Path $stage 'tools\BUSYBOX-LICENSE.txt') ($notice + $gpl)

& powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot 'licenses.ps1') -Out (Join-Path $stage 'THIRD-PARTY-LICENSES.txt')
if ($LASTEXITCODE -ne 0) { throw "licenses.ps1 failed" }

$zip = Join-Path $out "$name.zip"
if (Test-Path $zip) { Remove-Item -Force $zip }
# Entry by entry: .NET Framework's ZipFile.CreateFromDirectory writes "\" into entry names, which
# the zip format doesn't allow (other unzippers then make files named "tools\busybox.exe").
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
$stream = [IO.File]::Open($zip, [IO.FileMode]::CreateNew)
$archive = New-Object IO.Compression.ZipArchive($stream, [IO.Compression.ZipArchiveMode]::Create)
try {
    foreach ($file in (Get-ChildItem -Recurse -File $stage | Sort-Object FullName)) {
        $entry = "$name/" + $file.FullName.Substring($stage.Length + 1).Replace('\', '/')
        [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $file.FullName, $entry, [IO.Compression.CompressionLevel]::Optimal) | Out-Null
    }
} finally {
    $archive.Dispose()
    $stream.Dispose()
}

$hash = (Get-FileHash -Algorithm SHA256 $zip).Hash.ToLower()
"$hash  $name.zip" | Set-Content -Encoding ascii (Join-Path $out "$name.zip.sha256")
# busybox's source, for the release downloads (GPL v2 section 3).
Copy-Item $busyboxSource $out
Get-ChildItem -Recurse -File $stage | ForEach-Object { "  {0,10:N0}  {1}" -f $_.Length, $_.FullName.Substring($stage.Length + 1) }
"{0} ({1:N1} MB)`nSHA256 {2}" -f $zip, ((Get-Item $zip).Length / 1MB), $hash
if ($ZipOnly) { return }

$iscc = $env:ISCC
if (-not $iscc) {
    $iscc = @("$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe", "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe", "$env:ProgramFiles\Inno Setup 6\ISCC.exe") |
        Where-Object { Test-Path $_ } | Select-Object -First 1
}
if (-not $iscc) { throw "Inno Setup 6 was not found: winget install JRSoftware.InnoSetup, set ISCC, or use -ZipOnly" }
$images = Join-Path $repo 'target\installer\images'
& powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot 'installer-images.ps1') -Out $images
if ($LASTEXITCODE -ne 0) { throw "installer-images.ps1 failed" }
# Windows file versions are four numbers: the pre-release part is left out.
$numeric = ($version -split '[-+]')[0] + '.0'
# The license page wraps text itself: join each paragraph of LICENSE into one line.
$license = Join-Path $repo 'target\installer\LICENSE.txt'
$paragraphs = [IO.File]::ReadAllText((Join-Path $repo 'LICENSE')).Replace("`r`n", "`n").Trim() -split "`n\s*`n" |
    ForEach-Object { ($_ -split "`n" | ForEach-Object { $_.Trim() }) -join ' ' }
Write-Crlf $license (($paragraphs -join "`n`n") + "`n")
$isccArgs = @('/Q', "/DAppVersion=$version", "/DNumericVersion=$numeric", "/DStage=$stage", "/DImages=$images", "/DOutDir=$out", "/DLicense=$license")
if ($signTool) {
    # $f is the file Inno Setup signs, $q a quote (ISCC's /S sign tool syntax).
    $quote = { param($a) if ($a -match '\s') { '$q' + $a + '$q' } else { $a } }
    $line = (@($signTool) + $signArgs | ForEach-Object { & $quote $_ }) -join ' '
    $isccArgs += @("/Sclimsign=$line `$f", '/DSignTool=climsign')
}
$setup = Join-Path $out "climinal-$version-setup.exe"
if (Test-Path $setup) { Remove-Item -Force $setup }
& $iscc @isccArgs (Join-Path $repo 'installer\climinal.iss')
if ($LASTEXITCODE -ne 0) { throw "Inno Setup failed" }
$hash = (Get-FileHash -Algorithm SHA256 $setup).Hash.ToLower()
"$hash  climinal-$version-setup.exe" | Set-Content -Encoding ascii "$setup.sha256"
"{0} ({1:N1} MB)`nSHA256 {2}" -f $setup, ((Get-Item $setup).Length / 1MB), $hash
