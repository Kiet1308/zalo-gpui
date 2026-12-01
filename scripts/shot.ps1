# Drives a running window with posted messages (the real mouse is untouched) and saves a picture of it.
# -Attach uses the instance that is already running and leaves it running.
# Usage: shot.ps1 -Exe <exe> -Out <png> [-Arguments a,b] [-Clicks "x,y","r:x,y","w:x,y,notches","d:x,y,x,y","m:x,y"] [-Type text]
param([Parameter(Mandatory)][string]$Exe, [Parameter(Mandatory)][string]$Out, [string[]]$Arguments = @(), [string[]]$Clicks = @(), [string]$Type = "", [switch]$Attach)

Add-Type -AssemblyName System.Drawing
Add-Type @"
using System; using System.Runtime.InteropServices;
public static class W {
  [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr dc, uint f);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out R r);
  [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref P p);
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  public struct R { public int l, t, r, b; }
  public struct P { public int x, y; }
}
"@
[void][W]::SetProcessDPIAware()

$p = if ($Attach) { Get-Process ([IO.Path]::GetFileNameWithoutExtension($Exe)) | Select-Object -First 1 } elseif ($Arguments) { Start-Process $Exe -ArgumentList $Arguments -PassThru } else { Start-Process $Exe -PassThru }
for ($i = 0; $i -lt 200 -and $p.MainWindowHandle -eq 0; $i++) { Start-Sleep -Milliseconds 50; $p.Refresh() }
$h = $p.MainWindowHandle
Start-Sleep 2

# Click positions are pixels of the saved picture, which includes the title bar.
$r = New-Object W+R; [void][W]::GetWindowRect($h, [ref]$r)
$o = New-Object W+P; [void][W]::ClientToScreen($h, [ref]$o)
$dx = $o.x - $r.l; $dy = $o.y - $r.t

function At($x, $y) { [IntPtr](([int]$y -shl 16) -bor ([int]$x -band 0xffff)) }
foreach ($c in $Clicks) {
    if ($c.StartsWith("k:")) {
        # A key by virtual key code, such as k:27 for Escape.
        $vk = [IntPtr][int]$c.Substring(2)
        [void][W]::PostMessageW($h, 0x100, $vk, [IntPtr]1); [void][W]::PostMessageW($h, 0x101, $vk, [IntPtr]0xC0000001L)
        Start-Sleep -Milliseconds 600
        continue
    }
    if ($c.StartsWith("t:")) {
        foreach ($ch in $c.Substring(2).ToCharArray()) { [void][W]::PostMessageW($h, 0x102, [IntPtr][int]$ch, [IntPtr]1); Start-Sleep -Milliseconds 15 }
        Start-Sleep -Milliseconds 300
        continue
    }
    if ($c.StartsWith("m:")) {
        # The mouse comes to rest.
        $n = $c.Substring(2).Split(",") | ForEach-Object { [int]$_ }
        foreach ($k in 3, 2, 1, 0) { [void][W]::PostMessageW($h, 0x200, [IntPtr]0, (At ($n[0] - $k - $dx) ($n[1] - $dy))); Start-Sleep -Milliseconds 60 }
        Start-Sleep -Milliseconds 900
        continue
    }
    if ($c.StartsWith("d:")) {
        # A drag from one point to another.
        $n = $c.Substring(2).Split(',') | ForEach-Object { [int]$_ }
        $from = At ($n[0] - $dx) ($n[1] - $dy)
        [void][W]::PostMessageW($h, 0x200, [IntPtr]0, $from); Start-Sleep -Milliseconds 100
        [void][W]::PostMessageW($h, 0x201, [IntPtr]1, $from)
        foreach ($k in 1..8) {
            $at = At ($n[0] + ($n[2] - $n[0]) * $k / 8 - $dx) ($n[1] + ($n[3] - $n[1]) * $k / 8 - $dy)
            [void][W]::PostMessageW($h, 0x200, [IntPtr]1, $at); Start-Sleep -Milliseconds 40
        }
        [void][W]::PostMessageW($h, 0x202, [IntPtr]0, (At ($n[2] - $dx) ($n[3] - $dy)))
        Start-Sleep -Milliseconds 700
        continue
    }
    $right = $c.StartsWith("r:"); $wheel = $c.StartsWith("w:")
    $n = ($c -replace '^[rw]:', '').Split(',')
    $n[0] = [int]$n[0] - $dx; $n[1] = [int]$n[1] - $dy
    $l = At $n[0] $n[1]
    [void][W]::PostMessageW($h, 0x200, [IntPtr]0, $l)
    Start-Sleep -Milliseconds 120
    if ($wheel) {
        # Wheel messages carry screen coordinates.
        $pt = New-Object W+P; $pt.x = $n[0]; $pt.y = $n[1]; [void][W]::ClientToScreen($h, [ref]$pt)
        $step = if ([int]$n[2] -lt 0) { -120 } else { 120 }
        for ($k = 0; $k -lt [Math]::Abs([int]$n[2]); $k++) {
            [void][W]::PostMessageW($h, 0x20A, [IntPtr]($step -shl 16), (At $pt.x $pt.y)); Start-Sleep -Milliseconds 40
        }
    } elseif ($right) {
        [void][W]::PostMessageW($h, 0x204, [IntPtr]2, $l); Start-Sleep -Milliseconds 40; [void][W]::PostMessageW($h, 0x205, [IntPtr]0, $l)
    } else {
        [void][W]::PostMessageW($h, 0x201, [IntPtr]1, $l); Start-Sleep -Milliseconds 40; [void][W]::PostMessageW($h, 0x202, [IntPtr]0, $l)
    }
    Start-Sleep -Milliseconds 900
}
foreach ($ch in $Type.ToCharArray()) { [void][W]::PostMessageW($h, 0x102, [IntPtr][int]$ch, [IntPtr]1); Start-Sleep -Milliseconds 15 }
Start-Sleep -Milliseconds 700

$r = New-Object W+R; [void][W]::GetWindowRect($h, [ref]$r)
$bmp = New-Object Drawing.Bitmap ($r.r - $r.l), ($r.b - $r.t)
$g = [Drawing.Graphics]::FromImage($bmp)
$dc = $g.GetHdc(); [void][W]::PrintWindow($h, $dc, 2); $g.ReleaseHdc($dc)
$bmp.Save($Out, [Drawing.Imaging.ImageFormat]::Png)
"{0}x{1} -> {2}" -f $bmp.Width, $bmp.Height, $Out
if (-not $Attach) { Stop-Process $p -Force -Confirm:$false }
