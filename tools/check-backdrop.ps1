# Run with -Interactive in a Windows desktop. The check briefly brings its own test
# windows to the front, then closes them. No other process is used as an input target.
param(
    [switch]$Interactive,
    [string]$Binary = (Join-Path $PSScriptRoot "../target/debug/laztty.exe"),
    [string]$Evidence = (Join-Path $PSScriptRoot "../target/measurements/backdrop")
)
$ErrorActionPreference = "Stop"
if (!$Interactive) {
    throw "Desktop checks require -Interactive; they show topmost windows, change focus and capture the screen."
}
$Binary = (Resolve-Path -LiteralPath $Binary).Path
$Evidence = [IO.Directory]::CreateDirectory($Evidence).FullName
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type -ReferencedAssemblies System.Drawing @'
using System;
using System.Drawing;
using System.Runtime.InteropServices;
public static class BackdropCheck {
    [DllImport("user32")] public static extern bool SetProcessDPIAware();
    [DllImport("user32")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int w, int z, uint flags);
    [DllImport("user32")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32")] public static extern void SwitchToThisWindow(IntPtr h, bool altTab);
    [DllImport("kernel32")] public static extern uint GetCurrentThreadId();
    [DllImport("user32")] public static extern uint GetWindowThreadProcessId(IntPtr h, IntPtr pid);
    [DllImport("user32")] public static extern bool AttachThreadInput(uint from, uint to, bool attach);
    public static bool Activate(IntPtr h) {
        if (GetForegroundWindow() == h) return true;
        SetForegroundWindow(h);
        if (GetForegroundWindow() == h) return true;
        SwitchToThisWindow(h,true);
        if (GetForegroundWindow() == h) return true;
        uint mine = GetCurrentThreadId();
        uint foreground = GetWindowThreadProcessId(GetForegroundWindow(),IntPtr.Zero);
        if (mine == foreground || !AttachThreadInput(mine,foreground,true)) return false;
        try { return SetForegroundWindow(h); }
        finally { AttachThreadInput(mine,foreground,false); }
    }
    [DllImport("user32")] public static extern bool PostMessage(IntPtr h, uint id, UIntPtr w, IntPtr l);
    [DllImport("user32")] public static extern IntPtr WindowFromPoint(Point pt);
    [DllImport("user32")] public static extern IntPtr GetAncestor(IntPtr h, uint flags);
    [DllImport("user32")] public static extern bool GetWindowRect(IntPtr h, out WinRect rect);
    [DllImport("user32")] public static extern bool ClientToScreen(IntPtr h, ref Point p);
    [DllImport("user32")] public static extern IntPtr SendMessage(IntPtr h, uint id, IntPtr w, IntPtr l);
    public struct WinRect { public int left,top,right,bottom; }
    public static void CheckFrame(IntPtr h) {
        WinRect r; GetWindowRect(h,out r);
        Point origin = new Point(); ClientToScreen(h,ref origin);
        if (origin.Y!=r.top) throw new Exception("Unexpected top frame: "+(origin.Y-r.top)+"px");
        int[] xs={r.left+1,(r.left+r.right)/2,r.right-2};
        int[] hits={13,12,14}; // HTTOPLEFT, HTTOP, HTTOPRIGHT
        for(int i=0;i<xs.Length;i++) {
            int lp=((r.top+1)<<16)|(xs[i]&65535);
            if (SendMessage(h,0x84,IntPtr.Zero,(IntPtr)lp).ToInt32()!=hits[i])
                throw new Exception("Missing native resize target at the top edge");
        }
    }
    public static int ColorCount(Bitmap shot, int r, int g, int b) {
        int count = 0;
        for (int y = 35; y < 150; y++)
            for (int x = 20; x < 550; x++) {
                Color c = shot.GetPixel(x,y);
                if (Math.Abs(c.R-r)<=5 && Math.Abs(c.G-g)<=5 && Math.Abs(c.B-b)<=5) count++;
            }
        return count;
    }
}
'@
[void][BackdropCheck]::SetProcessDPIAware()

function Wait-Desktop([int]$Milliseconds) {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        [Windows.Forms.Application]::DoEvents()
        Start-Sleep -Milliseconds 12
    } while ($timer.ElapsedMilliseconds -lt $Milliseconds)
}

function Set-TestForeground([IntPtr]$Hwnd) {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        [void][BackdropCheck]::Activate($Hwnd)
        Wait-Desktop 75
        if ([BackdropCheck]::GetForegroundWindow() -eq $Hwnd) { return }
    } while ($timer.ElapsedMilliseconds -lt 3000)
    throw "Test window $Hwnd could not acquire foreground"
}

function Measure-Backdrop([string]$Mode, [IntPtr]$Hwnd) {
    foreach ($point in @([Drawing.Point]::new(80,80), [Drawing.Point]::new(550,270))) {
        $screenPoint = [Drawing.Point]::new($panel.Left+$point.X, $panel.Top+$point.Y)
        $top = [BackdropCheck]::GetAncestor([BackdropCheck]::WindowFromPoint($screenPoint), 2)
        if ($top -ne $Hwnd) { throw "$Mode test window is occluded" }
    }
    $shot = [Drawing.Bitmap]::new(660,420)
    try {
        $graphics = [Drawing.Graphics]::FromImage($shot)
        try { $graphics.CopyFromScreen($panel.Left,$panel.Top,0,0,$shot.Size) }
        finally { $graphics.Dispose() }
        $red = $shot.GetPixel(145,160)
        $green = $shot.GetPixel(440,160)
        $range = 200..231 | ForEach-Object { $shot.GetPixel($_,270).R } | Measure-Object -Maximum -Minimum
        $shot.Save((Join-Path $Evidence "$Mode.png"))
        $record = [pscustomobject]@{
            Mode = $Mode
            Hwnd = $Hwnd.ToInt64()
            Foreground = [BackdropCheck]::GetForegroundWindow().ToInt64()
            Red = "$($red.R),$($red.G),$($red.B)"
            Green = "$($green.R),$($green.G),$($green.B)"
            ColorDifference = [Math]::Abs([int]$red.R-$green.R)+[Math]::Abs([int]$red.G-$green.G)
            StripeContrast = $range.Maximum-$range.Minimum
            CyanGlyphPixels = [BackdropCheck]::ColorCount($shot,0,255,255)
            MagentaCellPixels = [BackdropCheck]::ColorCount($shot,255,0,255)
        }
        Write-Host ($record | ConvertTo-Json -Compress)
        return $record
    } finally { $shot.Dispose() }
}

$panel = [Windows.Forms.Form]::new()
$panel.FormBorderStyle = "None"
$panel.StartPosition = "Manual"
$panel.Bounds = [Drawing.Rectangle]::new(36,40,660,420)
$panel.TopMost = $true
$pattern = [Drawing.Bitmap]::new(660,420)
$g = [Drawing.Graphics]::FromImage($pattern)
try {
    $g.Clear([Drawing.Color]::Red)
    $g.FillRectangle([Drawing.Brushes]::Lime,330,0,330,420)
    for ($i=0; $i -lt 660; $i+=8) {
        $g.FillRectangle([Drawing.Brushes]::White,$i,230,4,140)
        $g.FillRectangle([Drawing.Brushes]::Black,$i+4,230,4,140)
    }
} finally { $g.Dispose() }
$panel.BackgroundImage = $pattern

# Cyan glyphs on the default background and explicitly magenta cells are fully
# opaque, independent of the chosen opacity of the terminal's default background.
$fixture = @'
$e = [char]27
[Console]::Write("$e[2J$e[3;1H$e[38;2;0;255;255m" + ("M" * 32) + "$e[0m`r`n$e[48;2;255;0;255m" + (" " * 32) + "$e[0m marker")
Start-Sleep -Seconds 40
'@
$encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($fixture))
$child = Join-Path $env:SystemRoot "System32/WindowsPowerShell/v1.0/powershell.exe"
$measurements = @{}
try {
    $panel.Show()
    Set-TestForeground $panel.Handle
    Wait-Desktop 250
    $measurements.baseline = Measure-Backdrop baseline $panel.Handle
    foreach ($mode in "opaque","transparent","acrylic") {
        $opacity = if ($mode -ne "opaque") { "--opacity 0.35 " } else { "" }
        $si = [Diagnostics.ProcessStartInfo]::new()
        $si.FileName = $Binary
        $si.UseShellExecute = $false
        $si.Arguments = "--no-config --background $mode ${opacity}-- `"$child`" -NoProfile -EncodedCommand $encoded"
        $proc = [Diagnostics.Process]::Start($si)
        try {
            for ($i=0; $i -lt 100; $i++) {
                Wait-Desktop 60
                $proc.Refresh()
                if ($proc.HasExited) { throw "$mode exited with $($proc.ExitCode)" }
                if ($proc.MainWindowHandle -ne 0) { break }
            }
            $hwnd = $proc.MainWindowHandle
            if (!$hwnd.ToInt64()) { throw "Missing $mode window" }
            [void][BackdropCheck]::SetWindowPos($hwnd, [IntPtr](-1), $panel.Left+8, $panel.Top+8, 620,390,0x40)
            Set-TestForeground $hwnd
            Wait-Desktop 1500
            if ([BackdropCheck]::GetForegroundWindow() -ne $hwnd) { throw "$mode could not acquire foreground (test $hwnd, foreground $([BackdropCheck]::GetForegroundWindow())); Acrylic requires an active test window" }
            $measurements[$mode] = Measure-Backdrop $mode $hwnd
            if ($mode -eq 'opaque') { [BackdropCheck]::CheckFrame($hwnd) }
            if ($mode -eq 'acrylic') {
                # Switch focus to a small test window outside the measured area.
                # DWM can replace inactive Acrylic with its solid fallback.
                $focusTarget = [Windows.Forms.Form]::new()
                try {
                    $focusTarget.StartPosition = 'Manual'
                    $focusTarget.Bounds = [Drawing.Rectangle]::new($panel.Right+12,$panel.Top,120,90)
                    $focusTarget.Show()
                    Set-TestForeground $focusTarget.Handle
                    Wait-Desktop 900
                    if ([BackdropCheck]::GetForegroundWindow() -ne $focusTarget.Handle) {throw "Could not set up inactive Acrylic comparison"}
                    $measurements.inactive = Measure-Backdrop 'acrylic-inactive' $hwnd
                } finally { $focusTarget.Dispose() }
            }
        } finally {
            if (!$proc.HasExited) {
                [void][BackdropCheck]::PostMessage($proc.MainWindowHandle,0x10,[UIntPtr]::Zero,[IntPtr]::Zero)
                if (!$proc.WaitForExit(3000)) { $proc.Kill(); throw "$mode failed to close" }
            }
            $proc.Dispose()
        }
    }
} finally {
    $panel.Close()
    $panel.Dispose()
    $pattern.Dispose()
}
if ($measurements.baseline.StripeContrast -lt 240) { throw "Invalid control pattern" }
if ($measurements.opaque.ColorDifference -gt 5 -or $measurements.opaque.StripeContrast -gt 5) {
    throw "Opaque mode showed the underlay"
}
if ($measurements.transparent.ColorDifference -lt 100 -or $measurements.transparent.StripeContrast -lt 100) {
    throw "Transparent mode hid or blurred the underlay"
}
if ($measurements.acrylic.ColorDifference -lt 30 -or $measurements.acrylic.StripeContrast -gt 30) {
    throw "Acrylic did not blur the underlay. Verify Windows transparency effects are enabled."
}
foreach ($mode in "opaque","transparent","acrylic") {
    if ($measurements[$mode].CyanGlyphPixels -lt 20 -or $measurements[$mode].MagentaCellPixels -lt 100) {
        throw "$mode lost the opaque foreground or explicit cell background"
    }
}
Write-Host "Verified backgrounds, glyphs and explicit cell colors. Evidence in $Evidence"
