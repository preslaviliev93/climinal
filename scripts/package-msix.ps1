param(
    [string]$IdentityName = $(if ($env:CLIMINAL_STORE_NAME) { $env:CLIMINAL_STORE_NAME } else { 'preslaviliev93.climinal' }),
    [string]$Publisher = $(if ($env:CLIMINAL_STORE_PUBLISHER) { $env:CLIMINAL_STORE_PUBLISHER } else { 'CN=9956018F-D5F3-4E48-8FD5-B611E06C5CB9' }),
    [string]$PublisherDisplayName = $(if ($env:CLIMINAL_STORE_PUBLISHER_NAME) { $env:CLIMINAL_STORE_PUBLISHER_NAME } else { 'preslaviliev93' }),
    [string]$CertThumbprint = ""
)
# Builds climinal's Microsoft Store package (T9.8): target\package\climinal-X.Y.Z-store.msix.
#
# Run scripts\package.ps1 first (-ZipOnly is enough): the package holds the same files as its
# stage folder, minus the portable marker and README.txt, plus AppxManifest.xml, the Store icons
# (drawn from assets\icon) and resources.pri.
#
# The identity is climinal's reservation in Partner Center (Product management > Product identity);
# the parameters or CLIMINAL_STORE_NAME, CLIMINAL_STORE_PUBLISHER and CLIMINAL_STORE_PUBLISHER_NAME
# override it. The Store signs the package itself, so the upload stays unsigned. For a local test
# install, -CertThumbprint signs it with a certificate whose subject equals -Publisher.
#
# Needs the Windows 10/11 SDK (makeappx.exe, makepri.exe; set CLIMINAL_SDK_BIN to override).
# Usage: powershell -ExecutionPolicy Bypass -File scripts\package-msix.ps1 [-IdentityName ...] [-Publisher ...] [-PublisherDisplayName ...]
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot
Set-Location $repo

foreach ($p in 'IdentityName', 'Publisher', 'PublisherDisplayName') {
    if (-not (Get-Variable $p -ValueOnly)) { throw "-$p is missing (Partner Center > Product identity)" }
}
if ($Publisher -notmatch '^CN=') { throw "-Publisher must be the distinguished name from Partner Center, starting with CN=" }

$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
# The Store wants four numbers with the last one 0; a pre-release suffix has no place in it.
if ($version -notmatch '^(\d+)\.(\d+)\.(\d+)$') { throw "the Store needs a plain X.Y.Z version, Cargo.toml has $version" }
$msixVersion = "$version.0"

$stage = Join-Path $repo "target\package\climinal-$version-portable"
if (-not (Test-Path (Join-Path $stage 'climinal.exe'))) { throw "$stage is missing: run scripts\package.ps1 -ZipOnly first" }

$sdk = $env:CLIMINAL_SDK_BIN
if (-not $sdk) {
    $sdk = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\10.*\x64\makeappx.exe" -ErrorAction SilentlyContinue |
        Sort-Object { [version]$_.Directory.Parent.Name } | Select-Object -Last 1 | ForEach-Object { $_.DirectoryName }
}
if (-not $sdk -or -not (Test-Path (Join-Path $sdk 'makeappx.exe'))) { throw "makeappx.exe not found: install the Windows SDK or set CLIMINAL_SDK_BIN" }
$makeappx = Join-Path $sdk 'makeappx.exe'
$makepri = Join-Path $sdk 'makepri.exe'

$out = Join-Path $repo 'target\package'
$layout = Join-Path $out 'msix-layout'
if (Test-Path $layout) { Remove-Item -Recurse -Force $layout }
New-Item -ItemType Directory -Force $layout | Out-Null
Copy-Item -Recurse (Join-Path $stage '*') $layout -Exclude 'climinal.portable', 'README.txt'
if (Test-Path (Join-Path $layout 'climinal.portable')) { throw "the portable marker must not be in the package" }

# The manifest.
$esc = [Security.SecurityElement]
$manifest = [IO.File]::ReadAllText((Join-Path $repo 'packaging\msix\AppxManifest.xml'))
$manifest = $manifest.Replace('{IDENTITY_NAME}', $esc::Escape($IdentityName)).Replace('{PUBLISHER}', $esc::Escape($Publisher)).
    Replace('{PUBLISHER_DISPLAY_NAME}', $esc::Escape($PublisherDisplayName)).Replace('{VERSION}', $msixVersion)
if ($manifest -match '\{[A-Z_]+\}') { throw "the manifest still has a placeholder: $($Matches[0])" }
[IO.File]::WriteAllText((Join-Path $layout 'AppxManifest.xml'), $manifest, (New-Object System.Text.UTF8Encoding $false))

# The icons: the hand-drawn small sizes where they exist, the 512 px master scaled for the rest.
# "altform-unplated" sizes are the taskbar and Start icons without a coloured plate behind them.
Add-Type -AssemblyName System.Drawing
$assets = Join-Path $layout 'Assets'
New-Item -ItemType Directory -Force $assets | Out-Null
$icons = Join-Path $repo 'assets\icon'
function Save-Icon([string]$name, [int]$canvas, [int]$size) {
    $hand = Join-Path $icons "climinal-$size.png"
    $src = if (Test-Path $hand) { $hand } else { Join-Path $icons 'climinal-512.png' }
    $img = [Drawing.Image]::FromFile($src)
    try {
        $bmp = New-Object Drawing.Bitmap($canvas, $canvas, [Drawing.Imaging.PixelFormat]::Format32bppArgb)
        $g = [Drawing.Graphics]::FromImage($bmp)
        $g.InterpolationMode = [Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
        $g.PixelOffsetMode = [Drawing.Drawing2D.PixelOffsetMode]::HighQuality
        $g.SmoothingMode = [Drawing.Drawing2D.SmoothingMode]::HighQuality
        $g.Clear([Drawing.Color]::Transparent)
        $off = [int][Math]::Floor(($canvas - $size) / 2)
        $g.DrawImage($img, $off, $off, $size, $size)
        $g.Dispose()
        $bmp.Save((Join-Path $assets $name), [Drawing.Imaging.ImageFormat]::Png)
        $bmp.Dispose()
    } finally { $img.Dispose() }
}
foreach ($t in 16, 24, 32, 48, 256) {
    Save-Icon "Square44x44Logo.targetsize-$t.png" $t $t
    Save-Icon "Square44x44Logo.targetsize-${t}_altform-unplated.png" $t $t
}
foreach ($s in @(@{ q = 100; f = 1 }, @{ q = 200; f = 2 })) {
    Save-Icon "Square44x44Logo.scale-$($s.q).png" (44 * $s.f) (44 * $s.f)
    # Start tiles: the icon at two thirds, centred, like the system apps.
    Save-Icon "Square150x150Logo.scale-$($s.q).png" (150 * $s.f) (100 * $s.f)
    Save-Icon "StoreLogo.scale-$($s.q).png" (50 * $s.f) (50 * $s.f)
}

# resources.pri, so Windows picks the right icon size for each place and scale.
$pri = Join-Path $out 'msix-priconfig.xml'
& $makepri createconfig /cf $pri /dq en-US /pv 10.0.0 /o | Out-Null
if ($LASTEXITCODE -ne 0) { throw "makepri createconfig failed" }
# One index for everything: the default config splits scales and languages into resource packs,
# which only a bundle can carry, so a lone package would lose its 200 % icons.
$config = [xml](Get-Content -Raw $pri)
foreach ($node in @($config.SelectNodes('//packaging'))) { [void]$node.ParentNode.RemoveChild($node) }
$config.Save($pri)
& $makepri new /pr $layout /cf $pri /mn (Join-Path $layout 'AppxManifest.xml') /of (Join-Path $layout 'resources.pri') /o | Out-Null
if ($LASTEXITCODE -ne 0) { throw "makepri new failed" }
Remove-Item $pri

$msix = Join-Path $out "climinal-$version-store.msix"
& $makeappx pack /d $layout /p $msix /o | Out-Null
if ($LASTEXITCODE -ne 0) { throw "makeappx pack failed" }

if ($CertThumbprint) {
    $signTool = Join-Path $sdk 'signtool.exe'
    & $signTool sign /sha1 $CertThumbprint /fd sha256 $msix
    if ($LASTEXITCODE -ne 0) { throw "signing the test package failed" }
}

$hash = (Get-FileHash -Algorithm SHA256 $msix).Hash.ToLowerInvariant()
"{0} *{1}" -f $hash, (Split-Path $msix -Leaf) | Set-Content -Encoding ascii "$msix.sha256"
Write-Host ("{0} ({1:N1} MB, version {2})" -f $msix, ((Get-Item $msix).Length / 1MB), $msixVersion)
