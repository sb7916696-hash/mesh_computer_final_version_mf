Add-Type -AssemblyName System.Drawing

$iconDir = Join-Path $PSScriptRoot "..\apps\desktop\src-tauri\icons"
New-Item -ItemType Directory -Force -Path $iconDir | Out-Null

function New-MeshBitmap([int]$size) {
    $bmp = New-Object System.Drawing.Bitmap($size, $size)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $g.TextRenderingHint = [System.Drawing.Text.TextRenderingHint]::AntiAliasGridFit
    $rect = New-Object System.Drawing.Rectangle(0, 0, $size, $size)
    $brush = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
        $rect,
        [System.Drawing.Color]::FromArgb(255, 79, 70, 229),
        [System.Drawing.Color]::FromArgb(255, 14, 165, 233),
        45.0
    )
    $g.FillRectangle($brush, $rect)

    # three linked nodes suggest a mesh
    $pen = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(120, 255, 255, 255), [Math]::Max(2, $size * 0.02))
    $cx = $size / 2.0
    $cy = $size / 2.0
    $r = $size * 0.30
    $pts = @(
        (New-Object System.Drawing.PointF([float]($cx), [float]($cy - $r))),
        (New-Object System.Drawing.PointF([float]($cx - $r * 0.87), [float]($cy + $r * 0.5))),
        (New-Object System.Drawing.PointF([float]($cx + $r * 0.87), [float]($cy + $r * 0.5)))
    )
    $g.DrawLine($pen, $pts[0], $pts[1])
    $g.DrawLine($pen, $pts[1], $pts[2])
    $g.DrawLine($pen, $pts[2], $pts[0])

    $nodeBrush = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::White)
    $nr = [Math]::Max(2.5, $size * 0.055)
    foreach ($p in $pts) {
        $g.FillEllipse($nodeBrush, [float]($p.X - $nr), [float]($p.Y - $nr), [float]($nr * 2), [float]($nr * 2))
    }

    $font = New-Object System.Drawing.Font("Segoe UI", [float]($size * 0.20), [System.Drawing.FontStyle]::Bold, [System.Drawing.GraphicsUnit]::Pixel)
    $fmt = New-Object System.Drawing.StringFormat
    $fmt.Alignment = [System.Drawing.StringAlignment]::Center
    $fmt.LineAlignment = [System.Drawing.StringAlignment]::Center
    $textRect = New-Object System.Drawing.RectangleF(0, [float]($size * 0.60), [float]$size, [float]($size * 0.30))
    $g.DrawString("MESH", $font, $nodeBrush, $textRect, $fmt)

    $g.Dispose()
    return $bmp
}

foreach ($size in @(32, 128, 256, 512)) {
    $bmp = New-MeshBitmap $size
    $bmp.Save((Join-Path $iconDir ("{0}x{0}.png" -f $size)), [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
}

# canonical names expected by tauri.conf.json
Copy-Item (Join-Path $iconDir "256x256.png") (Join-Path $iconDir "icon.png") -Force
Copy-Item (Join-Path $iconDir "256x256.png") (Join-Path $iconDir "128x128@2x.png") -Force

# Build a real 256x256 PNG-compressed ICO
$pngPath = Join-Path $iconDir "256x256.png"
$png = [System.IO.File]::ReadAllBytes($pngPath)
$icoPath = Join-Path $iconDir "icon.ico"
$fs = [System.IO.File]::Create($icoPath)
$bw = New-Object System.IO.BinaryWriter($fs)
$bw.Write([UInt16]0)          # reserved
$bw.Write([UInt16]1)          # icon type
$bw.Write([UInt16]1)          # image count
$bw.Write([byte]0)            # width 256
$bw.Write([byte]0)            # height 256
$bw.Write([byte]0)            # palette
$bw.Write([byte]0)            # reserved
$bw.Write([UInt16]1)          # color planes
$bw.Write([UInt16]32)         # bits per pixel
$bw.Write([UInt32]$png.Length)
$bw.Write([UInt32]22)         # offset
$bw.Write($png)
$bw.Flush()
$bw.Close()
$fs.Close()

Write-Output "icons written to $iconDir"
Get-ChildItem $iconDir | Select-Object Name, Length | Format-Table -AutoSize
