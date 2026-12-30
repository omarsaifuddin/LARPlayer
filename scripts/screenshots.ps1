# Run from the repo root on Windows at 100% scaling. Requires Git history,
# FFmpeg with libwebp, and a local synced .lrc for Disconnect by Hollow Crown.
param(
    [string]$Lyrics = (Join-Path ([Environment]::GetFolderPath('MyMusic')) 'Hollow Crown\Disconnect\Hollow Crown - Disconnect.lrc'),
    [string[]]$Scene = @(
        'ribbon-colour', 'ribbon-monochrome', 'ribbon-classic-colour', 'ribbon-classic-monochrome',
        'aero-aurora-colour', 'aero-aurora-monochrome', 'aero-skyline-monochrome', 'album-colours-monochrome'
    )
)
$ErrorActionPreference = 'Stop'
Get-Command ffmpeg -ErrorAction Stop | Out-Null
if ($Scene -like '*-monochrome') { $Lyrics = (Resolve-Path -LiteralPath $Lyrics).Path }
$build = cargo test --locked --bin LARPlayer --no-run --message-format=json-render-diagnostics
if ($LASTEXITCODE) { throw 'Screenshot build failed' }
$binary = $build | ForEach-Object { ConvertFrom-Json $_ } |
    Where-Object { $_.executable -and $_.target.name -eq 'LARPlayer' } |
    Select-Object -Last 1 -ExpandProperty executable
if (!$binary) { throw 'No screenshot executable' }

# Measure the client, since Windows includes invisible resize borders in the
# window bounds. Print only this process's client, including its GPU layers.
Add-Type -AssemblyName System.Drawing
if (!('PlayerCapture' -as [type])) {
Add-Type -ReferencedAssemblies System.Drawing -TypeDefinition @'
using System;
using System.Drawing;
using System.Runtime.InteropServices;
public static class PlayerCapture {
    struct Rect { public int left, top, right, bottom; }
    [DllImport("user32.dll")] static extern bool GetClientRect(IntPtr h, out Rect r);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h, out Rect r);
    [DllImport("user32.dll")] static extern uint GetDpiForWindow(IntPtr h);
    [DllImport("user32.dll")] static extern bool SetWindowPos(IntPtr h, IntPtr z, int x, int y, int w, int height, uint flags);
    [DllImport("user32.dll")] static extern bool PrintWindow(IntPtr h, IntPtr dc, uint flags);
    const int Width = 1280, Height = 760;
    public static void Resize(IntPtr h) {
        Rect w, c;
        if (GetDpiForWindow(h) != 96) throw new Exception("Use a display at 100% scaling");
        if (!GetWindowRect(h, out w) || !GetClientRect(h, out c) ||
            !SetWindowPos(h, IntPtr.Zero, 0, 0, Width + w.right - w.left - c.right,
                          Height + w.bottom - w.top - c.bottom, 6))
            throw new Exception("Could not resize the player");
    }
    public static void Save(IntPtr h, string path) {
        Rect c;
        if (!GetClientRect(h, out c) || c.right != Width || c.bottom != Height)
            throw new Exception("Expected a 1280x760 player client");
        using (var bmp = new Bitmap(Width, Height, System.Drawing.Imaging.PixelFormat.Format24bppRgb)) {
            using (var g = Graphics.FromImage(bmp)) {
                var dc = g.GetHdc();
                try {
                    if (!PrintWindow(h, dc, 3)) throw new Exception("PrintWindow failed");
                } finally { g.ReleaseHdc(dc); }
            }
            bmp.Save(path, System.Drawing.Imaging.ImageFormat.Png);
        }
    }
}
'@
}

$stage = (New-Item -ItemType Directory -Path "target/screenshots/$([guid]::NewGuid())" -Force).FullName
foreach ($name in $Scene) {
    if ($name -notmatch '^(ribbon(-classic)?|aero-(aurora|skyline)|album-colours)-(colour|monochrome)$') {
        throw "Unknown scene $name"
    }
    Write-Host "Capturing $name"
    $info = New-Object System.Diagnostics.ProcessStartInfo
    $info.FileName = $binary
    $info.Arguments = 'ui::screenshots::capture --ignored --exact --nocapture'
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.WindowStyle = 'Hidden'
    $info.EnvironmentVariables['LARPLAYER_CONFIG_DIR'] = "$stage/$name"
    $info.EnvironmentVariables['LARPLAYER_SCREENSHOT'] = $name
    $info.EnvironmentVariables['LARPLAYER_SCREENSHOT_LRC'] = $Lyrics
    $app = [System.Diagnostics.Process]::Start($info)
    try {
        for ($i = 0; $i -lt 100 -and !$app.HasExited -and $app.MainWindowHandle -eq [IntPtr]::Zero; $i++) {
            Start-Sleep -Milliseconds 100
            $app.Refresh()
        }
        if ($app.HasExited -or $app.MainWindowHandle -eq [IntPtr]::Zero) { throw 'Missing player window' }
        [PlayerCapture]::Resize($app.MainWindowHandle)
        # Let the album transition, lyric scroll and native layers settle.
        Start-Sleep -Milliseconds 3600
        if ($app.HasExited) { throw "Player exited before capturing $name" }
        [PlayerCapture]::Save($app.MainWindowHandle, "$stage/$name.png")
    } finally {
        if (!$app.HasExited) {
            $null = $app.CloseMainWindow()
            if (!$app.WaitForExit(5000)) { $app.Kill() }
        }
        $app.Dispose()
    }
    ffmpeg -loglevel error -i "$stage/$name.png" -c:v libwebp -quality 93 -compression_level 6 "$stage/$name.webp"
    if ($LASTEXITCODE) { throw "WebP encoding failed for $name" }
}
foreach ($name in $Scene) {
    Copy-Item -LiteralPath "$stage/$name.webp" -Destination "assets/screenshots/$name.webp"
}
