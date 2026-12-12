param([Parameter(Mandatory)][string]$Out)
# Draws the installer's wizard images from the app icon (assets\icon\climinal-512.png), in the
# icon's own colours, so they never drift from it:
#   wizard-<w>.png  the tall image on the Welcome and Finished pages (164:314), one per DPI step
#   small-<n>.png   the square image at the top right of the other pages
# The sizes are the ones Inno Setup 6.6+ shows at 100/150/200 % (see its WizardImageFile help).
# Usage: powershell -File scripts\installer-images.ps1 -Out target\installer\images
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
$repo = Split-Path $PSScriptRoot
$icon = [Drawing.Image]::FromFile((Join-Path $repo 'assets\icon\climinal-512.png'))
New-Item -ItemType Directory -Force $Out | Out-Null

function New-Canvas([int]$w, [int]$h) {
    $bmp = New-Object Drawing.Bitmap $w, $h, ([Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = 'AntiAlias'
    $g.InterpolationMode = 'HighQualityBicubic'
    $g.PixelOffsetMode = 'HighQuality'
    $g.TextRenderingHint = 'AntiAliasGridFit'
    return $bmp, $g
}

# Tall image: the icon's blue-to-teal gradient, a soft light from the top left, the icon and
# the name.
foreach ($size in @(@(202, 386), @(336, 643), @(430, 824))) {
    $w, $h = $size
    $bmp, $g = New-Canvas $w $h
    $rect = New-Object Drawing.Rectangle 0, 0, $w, $h
    $bg = New-Object Drawing.Drawing2D.LinearGradientBrush $rect, ([Drawing.Color]::Black), ([Drawing.Color]::Black), 60.0
    $blend = New-Object Drawing.Drawing2D.ColorBlend 3
    $blend.Colors = @([Drawing.ColorTranslator]::FromHtml('#2a7bff'), [Drawing.ColorTranslator]::FromHtml('#1650d8'), [Drawing.ColorTranslator]::FromHtml('#00b3a8'))
    $blend.Positions = @(0.0, 0.55, 1.0)
    $bg.InterpolationColors = $blend
    $g.FillRectangle($bg, $rect)

    $glow = New-Object Drawing.Drawing2D.GraphicsPath
    $glow.AddEllipse([int](-0.6 * $w), [int](-0.35 * $h), [int](1.9 * $w), [int](1.0 * $h))
    $glowBrush = New-Object Drawing.Drawing2D.PathGradientBrush $glow
    $glowBrush.CenterPoint = New-Object Drawing.PointF ([float](0.25 * $w)), ([float](0.12 * $h))
    $glowBrush.CenterColor = [Drawing.Color]::FromArgb(80, 255, 255, 255)
    $glowBrush.SurroundColors = @([Drawing.Color]::FromArgb(0, 255, 255, 255))
    $g.FillPath($glowBrush, $glow)

    $side = [int](0.56 * $w)
    $x = [int](($w - $side) / 2)
    $y = [int](0.30 * $h)
    $shadow = New-Object Drawing.SolidBrush ([Drawing.Color]::FromArgb(40, 0, 20, 60))
    $off = [int]($side * 0.04)
    $g.FillEllipse($shadow, $x + $off, $y + $side - $off, $side - 2 * $off, [int]($side * 0.12))
    $g.DrawImage($icon, $x, $y, $side, $side)

    $font = New-Object Drawing.Font 'Segoe UI Semibold', ([float](0.105 * $w)), ([Drawing.FontStyle]::Regular), ([Drawing.GraphicsUnit]::Pixel)
    $fmt = New-Object Drawing.StringFormat
    $fmt.Alignment = 'Center'
    $textRect = New-Object Drawing.RectangleF 0, ([float]($y + $side + 0.06 * $h)), $w, ([float](0.2 * $h))
    $g.DrawString('climinal', $font, [Drawing.Brushes]::White, $textRect, $fmt)

    $g.Dispose()
    $bmp.Save((Join-Path $Out "wizard-$w.png"), [Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
}

# Small image: the icon on its own (it has its own tile and transparent corners).
foreach ($n in 58, 97, 124) {
    $bmp, $g = New-Canvas $n $n
    $g.DrawImage($icon, 0, 0, $n, $n)
    $g.Dispose()
    $bmp.Save((Join-Path $Out "small-$n.png"), [Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
}
$icon.Dispose()
