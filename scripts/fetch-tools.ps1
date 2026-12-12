# Downloads the pinned third-party tools into tools\ (they are never committed to git) and
# verifies their SHA256. build.rs then copies them next to the built climinal.exe.
#
#   busybox-w32 (GPLv2) - https://frippery.org/busybox/ - the "Linux shell" (T2.3).
#   64-bit build with a UTF-8 manifest ("w64u"; Windows 10 1903 or later). The hash is the one
#   published in https://frippery.org/files/busybox/SHA256SUM for this release.
#
# Usage: powershell -ExecutionPolicy Bypass -File scripts\fetch-tools.ps1
$ErrorActionPreference = 'Stop'
$BusyboxRelease = 'FRP-6354-g5f09fb446'
$BusyboxSha256 = '36b266923fc5765b42f5f981319f39568498fba60b53ccf26e8fc1e575e2a9a9'

$root = Split-Path -Parent $PSScriptRoot
$tools = Join-Path $root 'tools'
New-Item -ItemType Directory -Force $tools | Out-Null
$dest = Join-Path $tools 'busybox.exe'

function Get-Sha256([string]$path) { (Get-FileHash -Algorithm SHA256 $path).Hash.ToLowerInvariant() }

if ((Test-Path $dest) -and (Get-Sha256 $dest) -eq $BusyboxSha256) {
    "busybox $BusyboxRelease is up to date"
    exit 0
}
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
$url = "https://frippery.org/files/busybox/busybox-w64u-$BusyboxRelease.exe"
$tmp = "$dest.download"
"downloading $url"
Invoke-WebRequest -Uri $url -OutFile $tmp -UseBasicParsing
$hash = Get-Sha256 $tmp
if ($hash -ne $BusyboxSha256) {
    Remove-Item $tmp
    throw "SHA256 mismatch for busybox: expected $BusyboxSha256, got $hash"
}
Move-Item -Force $tmp $dest
Set-Content -Encoding ascii (Join-Path $tools 'busybox.version') $BusyboxRelease
"busybox $BusyboxRelease -> $dest (SHA256 verified)"
