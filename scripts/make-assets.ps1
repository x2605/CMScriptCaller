# Draws the logo images of the package (package\Assets\*.png), the icon used by the installer
# (installer\app.ico) and the pictures of the installer's pages (installer\banner.bmp,
# installer\dialog.bmp). The results are committed, so this only needs to run when the logo changes:
#
#   .\scripts\make-assets.ps1
#
# (ASCII only on purpose: Windows PowerShell 5.1 misreads UTF-8 files without BOM)

$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
Add-Type -AssemblyName System.Drawing

# A dark blue square with a white ">_" prompt, as PNG bytes.
function New-LogoPng([int]$size) {
    $bitmap = New-Object System.Drawing.Bitmap $size, $size
    $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
    $stream = New-Object System.IO.MemoryStream
    try {
        $graphics.SmoothingMode = 'AntiAlias'
        $graphics.TextRenderingHint = 'AntiAliasGridFit'
        $graphics.Clear([System.Drawing.Color]::FromArgb(255, 32, 56, 100))
        $font = New-Object System.Drawing.Font 'Consolas', ($size * 0.36), ([System.Drawing.FontStyle]::Bold), ([System.Drawing.GraphicsUnit]::Pixel)
        $format = New-Object System.Drawing.StringFormat
        $format.Alignment = 'Center'
        $format.LineAlignment = 'Center'
        $rect = New-Object System.Drawing.RectangleF 0, 0, $size, $size
        $graphics.DrawString('>_', $font, [System.Drawing.Brushes]::White, $rect, $format)
        $bitmap.Save($stream, [System.Drawing.Imaging.ImageFormat]::Png)
        return , $stream.ToArray()
    }
    finally {
        $graphics.Dispose()
        $bitmap.Dispose()
        $stream.Dispose()
    }
}

# 1. package logos
$assets = Join-Path $root 'package\Assets'
New-Item -ItemType Directory -Force $assets | Out-Null
$logos = @{ 'StoreLogo.png' = 50; 'Square44x44Logo.png' = 44; 'Square150x150Logo.png' = 150 }
foreach ($name in $logos.Keys) {
    [System.IO.File]::WriteAllBytes((Join-Path $assets $name), (New-LogoPng $logos[$name]))
}

# 2. icon: an .ico file is a small directory followed by one image per size. Each image is stored
#    as a PNG, which Windows reads at every size.
$sizes = 16, 24, 32, 48, 64, 256
$images = @($sizes | ForEach-Object { , (New-LogoPng $_) })
$icon = New-Object System.IO.MemoryStream
$writer = New-Object System.IO.BinaryWriter $icon
$writer.Write([uint16]0)              # reserved
$writer.Write([uint16]1)              # type: icon
$writer.Write([uint16]$sizes.Count)
$offset = 6 + 16 * $sizes.Count
for ($i = 0; $i -lt $sizes.Count; $i++) {
    $edge = if ($sizes[$i] -ge 256) { 0 } else { $sizes[$i] }   # 0 stands for 256
    $writer.Write([byte]$edge)        # width
    $writer.Write([byte]$edge)        # height
    $writer.Write([byte]0)            # palette size
    $writer.Write([byte]0)            # reserved
    $writer.Write([uint16]1)          # color planes
    $writer.Write([uint16]32)         # bits per pixel
    $writer.Write([uint32]$images[$i].Length)
    $writer.Write([uint32]$offset)
    $offset += $images[$i].Length
}
foreach ($image in $images) { $writer.Write($image) }
$writer.Flush()
[System.IO.File]::WriteAllBytes((Join-Path $root 'installer\app.ico'), $icon.ToArray())

# 3. pictures of the installer's pages, in the sizes the stock pages expect.
#    Text is drawn over them by the installer, in black: over the left part of the banner, and
#    over the right part of the dialog picture. Those parts stay white.
$navy = [System.Drawing.Color]::FromArgb(255, 32, 56, 100)

function Save-Picture([int]$width, [int]$height, [string]$name, [scriptblock]$draw) {
    $bitmap = New-Object System.Drawing.Bitmap $width, $height, ([System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
    $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
    try {
        $graphics.SmoothingMode = 'AntiAlias'
        $graphics.TextRenderingHint = 'AntiAliasGridFit'
        $graphics.InterpolationMode = 'HighQualityBicubic'
        $graphics.Clear([System.Drawing.Color]::White)
        & $draw $graphics
        $bitmap.Save((Join-Path $root "installer\$name"), [System.Drawing.Imaging.ImageFormat]::Bmp)
    }
    finally {
        $graphics.Dispose()
        $bitmap.Dispose()
    }
}

function Draw-Logo($graphics, [int]$x, [int]$y, [int]$size) {
    $stream = New-Object System.IO.MemoryStream (, (New-LogoPng $size))
    $logo = [System.Drawing.Image]::FromStream($stream)
    try { $graphics.DrawImage($logo, $x, $y, $size, $size) }
    finally { $logo.Dispose(); $stream.Dispose() }
}

# The strip along the top of the inner pages: the logo at the right end
Save-Picture 493 58 'banner.bmp' {
    param($graphics)
    Draw-Logo $graphics 437 7 44
}

# The first and the last page: a navy panel on the left with the logo and the name
Save-Picture 493 312 'dialog.bmp' {
    param($graphics)
    $brush = New-Object System.Drawing.SolidBrush $navy
    $graphics.FillRectangle($brush, 0, 0, 164, 312)
    $brush.Dispose()
    $font = New-Object System.Drawing.Font 'Consolas', 64, ([System.Drawing.FontStyle]::Bold), ([System.Drawing.GraphicsUnit]::Pixel)
    $small = New-Object System.Drawing.Font 'Segoe UI', 15, ([System.Drawing.FontStyle]::Regular), ([System.Drawing.GraphicsUnit]::Pixel)
    $format = New-Object System.Drawing.StringFormat
    $format.Alignment = 'Center'
    $format.LineAlignment = 'Center'
    $graphics.DrawString('>_', $font, [System.Drawing.Brushes]::White, (New-Object System.Drawing.RectangleF 0, 96, 164, 80), $format)
    $graphics.DrawString('CMScriptCaller', $small, [System.Drawing.Brushes]::White, (New-Object System.Drawing.RectangleF 0, 180, 164, 24), $format)
    $font.Dispose(); $small.Dispose(); $format.Dispose()
}

Write-Host 'Wrote package\Assets\*.png, installer\app.ico, installer\banner.bmp and installer\dialog.bmp'
