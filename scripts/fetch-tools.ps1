# Downloads the pinned third-party tools into tools\ (they are never committed to git) and
# verifies their SHA256. build.rs then copies them next to the built climinal.exe.
#
#   busybox-w32 (GPLv2) - https://frippery.org/busybox/ - the "Linux shell" (T2.3).
#     64-bit build with a UTF-8 manifest ("w64u"; Windows 10 1903 or later). The hash is the one
#     published in https://frippery.org/files/busybox/SHA256SUM for this release.
#   busybox-w32 source tarball of the same release, published next to each climinal release
#     (GPL v2 section 3). Hash pinned when it was first downloaded (2026-12-12).
#   Windows Terminal's ConPTY (MIT) - NuGet package Microsoft.Windows.Console.ConPTY - conpty.dll
#     and OpenConsole.exe (x64), loaded instead of Windows' built-in console host: the same
#     host Windows Terminal ships, about 7x faster on big output. Hash pinned when it was
#     first downloaded (2026-12-12); both files must also carry a valid Microsoft signature.
#
# Usage: powershell -ExecutionPolicy Bypass -File scripts\fetch-tools.ps1
$ErrorActionPreference = 'Stop'
$BusyboxRelease = 'FRP-6354-g5f09fb446'
$BusyboxSha256 = '36b266923fc5765b42f5f981319f39568498fba60b53ccf26e8fc1e575e2a9a9'
$BusyboxSourceSha256 = '950d2c73e979e54c65c7723668406d1d6e740fc474f41516a82ddae805fbf24b'
# Same files, unchanged, as a "build dependency" pre-release of the climinal repository.
$ToolsMirror = "https://github.com/preslaviliev93/climinal/releases/download/deps-busybox-w32-$BusyboxRelease"
$ConptyVersion = '1.25.261109001'
$ConptySha256 = '3d77f535df848e44225c2a8912ac844fecb23f3057732b639f3034b587496f09'

$root = Split-Path -Parent $PSScriptRoot
$tools = Join-Path $root 'tools'
New-Item -ItemType Directory -Force $tools | Out-Null
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

function Get-Sha256([string]$path) { (Get-FileHash -Algorithm SHA256 $path).Hash.ToLowerInvariant() }

# Downloads $dest from the first of $urls that works, unless $dest already has $sha256. Each URL
# is tried with Invoke-WebRequest, then with curl.exe; a file with another hash is refused.
# frippery.org refuses downloads from some networks (GitHub's build machines among them), so the
# busybox files also have a mirror ($ToolsMirror): the hash pins make any source equally safe.
function Get-Pinned([string]$name, [string[]]$urls, [string]$dest, [string]$sha256) {
    if ((Test-Path $dest) -and (Get-Sha256 $dest) -eq $sha256) { "$name is up to date"; return }
    $tmp = "$dest.download"
    $errors = @()
    foreach ($url in $urls) {
        "downloading $url"
        if (Test-Path $tmp) { Remove-Item $tmp }
        try { Invoke-WebRequest -Uri $url -OutFile $tmp -UseBasicParsing }
        catch {
            $errors += "$url`: $($_.Exception.Message)"
            $curl = Get-Command curl.exe -ErrorAction SilentlyContinue
            if (-not $curl) { continue }
            & $curl.Source --fail --silent --show-error --location --output $tmp $url
            if ($LASTEXITCODE -ne 0) { $errors += "$url (curl)`: exit $LASTEXITCODE"; continue }
        }
        $hash = Get-Sha256 $tmp
        if ($hash -ne $sha256) {
            Remove-Item $tmp
            throw "SHA256 mismatch for $name from $url`: expected $sha256, got $hash"
        }
        Move-Item -Force $tmp $dest
        "$name -> $dest (SHA256 verified)"
        return
    }
    throw "could not download $name`n$($errors -join "`n")"
}

Get-Pinned "busybox $BusyboxRelease" @("https://frippery.org/files/busybox/busybox-w64u-$BusyboxRelease.exe",
    "$ToolsMirror/busybox-w64u-$BusyboxRelease.exe") (Join-Path $tools 'busybox.exe') $BusyboxSha256
Set-Content -Encoding ascii (Join-Path $tools 'busybox.version') $BusyboxRelease
Get-Pinned "busybox $BusyboxRelease source" @("https://frippery.org/files/busybox/busybox-w32-$BusyboxRelease.tgz",
    "$ToolsMirror/busybox-w32-$BusyboxRelease.tgz") `
    (Join-Path $tools "busybox-w32-$BusyboxRelease.tgz") $BusyboxSourceSha256

# ConPTY: the package is a zip; take the x64 files out of it.
$conptyDir = Join-Path $tools 'conpty'
New-Item -ItemType Directory -Force $conptyDir | Out-Null
$nupkg = Join-Path $conptyDir "microsoft.windows.console.conpty.$ConptyVersion.nupkg"
Get-Pinned "ConPTY $ConptyVersion" `
    "https://api.nuget.org/v3-flatcontainer/microsoft.windows.console.conpty/$ConptyVersion/microsoft.windows.console.conpty.$ConptyVersion.nupkg" `
    $nupkg $ConptySha256
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip = [IO.Compression.ZipFile]::OpenRead($nupkg)
try {
    $wanted = @{ 'runtimes/win-x64/native/conpty.dll' = 'conpty.dll'; 'build/native/runtimes/x64/OpenConsole.exe' = 'OpenConsole.exe' }
    foreach ($entry in $zip.Entries) {
        if ($wanted.ContainsKey($entry.FullName)) {
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, (Join-Path $tools $wanted[$entry.FullName]), $true)
        }
    }
} finally { $zip.Dispose() }
foreach ($f in 'conpty.dll', 'OpenConsole.exe') {
    $path = Join-Path $tools $f
    if (-not (Test-Path $path)) { throw "$f is missing from the ConPTY package" }
    $sig = Get-AuthenticodeSignature $path
    if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notmatch '^CN=Microsoft Corporation,') {
        Remove-Item $path
        throw "$f does not carry a valid Microsoft signature ($($sig.Status))"
    }
}
Set-Content -Encoding ascii (Join-Path $tools 'conpty.version') $ConptyVersion
"ConPTY $ConptyVersion -> tools\conpty.dll, tools\OpenConsole.exe (signatures verified)"
