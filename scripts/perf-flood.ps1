param([string]$Exe = "target\release\climinal.exe", [string]$OutDir = $env:TEMP, [int]$TimeoutSec = 600)
# T1.8 flood benchmark (results in docs/PERF.md): runs `cat` of a 50 MB file in WSL (Ubuntu-24.04)
# inside climinal and probes the window while it runs: WM_NULL round-trips (message loop
# responsiveness) and SetWindowPos moves (what a window drag needs). Also measures CPU during the
# flood and when idle afterwards, and saves a screenshot to $OutDir\flood.png.
# Usage: cargo build --release; powershell -ExecutionPolicy Bypass -File scripts\perf-flood.ps1
$setup = @'
[ -f /tmp/climinal-50mb.txt ] || head -c 37500000 /dev/urandom | base64 -w 119 > /tmp/climinal-50mb.txt
printf '%s\n' 'sleep 4' 's=$(date +%s.%N)' 'cat /tmp/climinal-50mb.txt' 'e=$(date +%s.%N)' 'echo "$s $e" > /tmp/climinal-perf.tmp && mv /tmp/climinal-perf.tmp /tmp/climinal-perf.txt' 'exec sleep 3600' > /tmp/climinal-flood.sh
'@
# Written as a file, without a BOM and with LF line ends: piped into bash, Windows PowerShell can
# still put a BOM in front of the first line, which then fails.
[IO.File]::WriteAllText("\\wsl.localhost\Ubuntu-24.04\tmp\climinal-setup.sh", $setup.Replace("`r", "") + "`n", (New-Object System.Text.UTF8Encoding $false))
wsl.exe -d Ubuntu-24.04 -- bash /tmp/climinal-setup.sh
$Exe = (Resolve-Path $Exe).Path
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class P {
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")] public static extern IntPtr SendMessageTimeout(IntPtr h, uint msg, IntPtr w, IntPtr l, uint flags, uint timeout, out IntPtr result);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint flags);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint flags);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, IntPtr l);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  public static IntPtr MainOf(uint pid) {
    IntPtr best = IntPtr.Zero; long bestArea = 0;
    EnumWindows((h, l) => {
      uint p; GetWindowThreadProcessId(h, out p);
      if (p == pid && IsWindowVisible(h)) {
        RECT r; GetWindowRect(h, out r);
        long a = (long)(r.Right - r.Left) * (r.Bottom - r.Top);
        if ((r.Right - r.Left) >= 200 && a > bestArea) { bestArea = a; best = h; }
      }
      return true;
    }, IntPtr.Zero);
    return best;
  }
}
"@
[P]::SetProcessDPIAware() | Out-Null
function Stats($vals) {
  $v = @($vals | Sort-Object); if ($v.Count -eq 0) { return "n/a" }
  "n={0} p50={1:N1} p95={2:N1} p99={3:N1} max={4:N1} ms" -f $v.Count, $v[[int](($v.Count - 1) * 0.5)], $v[[int](($v.Count - 1) * 0.95)], $v[[int](($v.Count - 1) * 0.99)], $v[-1]
}
$done = "\\wsl.localhost\Ubuntu-24.04\tmp\climinal-perf.txt"
wsl.exe -d Ubuntu-24.04 -- rm -f /tmp/climinal-perf.txt
$env:RUST_LOG = "climinal=info,climinal::perf=debug,warn"
$p = Start-Process -FilePath $Exe -ArgumentList "-e wsl.exe -d Ubuntu-24.04 -- bash /tmp/climinal-flood.sh" -PassThru
$h = [IntPtr]::Zero; $deadline = (Get-Date).AddSeconds(15)
while ($h -eq [IntPtr]::Zero -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 200; $h = [P]::MainOf([uint32]$p.Id) }
$r0 = New-Object P+RECT; [P]::GetWindowRect($h, [ref]$r0) | Out-Null
$samples = New-Object System.Collections.Generic.List[object]
$sw = [Diagnostics.Stopwatch]::new()
$i = 0; $end = (Get-Date).AddSeconds($TimeoutSec); $lastCheck = Get-Date
$cpu = @()
while ((Get-Date) -lt $end) {
  $now = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
  $res = [IntPtr]::Zero
  $sw.Restart(); [P]::SendMessageTimeout($h, 0, [IntPtr]::Zero, [IntPtr]::Zero, 2, 5000, [ref]$res) | Out-Null; $ping = $sw.Elapsed.TotalMilliseconds
  $move = $null
  if ($i % 5 -eq 0) {
    $dx = if (($i / 5) % 2 -eq 0) { 30 } else { 0 }
    # SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE
    $sw.Restart(); [P]::SetWindowPos($h, [IntPtr]::Zero, $r0.Left + $dx, $r0.Top, 0, 0, 0x0001 -bor 0x0004 -bor 0x0010) | Out-Null; $move = $sw.Elapsed.TotalMilliseconds
  }
  $samples.Add([pscustomobject]@{ t = $now; ping = $ping; move = $move })
  if (((Get-Date) - $lastCheck).TotalMilliseconds -ge 250) {
    $lastCheck = Get-Date
    $p.Refresh(); $cpu += [pscustomobject]@{ t = $now; cpu = $p.TotalProcessorTime.TotalMilliseconds }
  }
  if (Test-Path $done) { $seenAt = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds(); break }
  $i++
  Start-Sleep -Milliseconds 20
}
"samples total: {0}, span {1:N1} s, cpu points: {2}" -f $samples.Count, (($samples[-1].t - $samples[0].t) / 1000.0), $cpu.Count
$gaps = @(); for ($k = 1; $k -lt $samples.Count; $k++) { $gaps += $samples[$k].t - $samples[$k-1].t }; "loop gap: " + (Stats $gaps)
$times = (Get-Content $done).Trim().Split(' ')
# WSL's clock can be off from Windows': place the flood by when its end was seen here.
$dur = [int64](([double]$times[1] - [double]$times[0]) * 1000)
$fe = $seenAt; $fs = $fe - $dur
$flood = $samples | Where-Object { $_.t -ge $fs -and $_.t -le $fe }
$c = @($cpu | Where-Object { $_.t -ge $fs -and $_.t -le $fe + 300 })
"flood: {0:N2} s for 50 MB ({1:N1} MB/s)" -f (($fe - $fs) / 1000.0), (50.4 / (($fe - $fs) / 1000.0))
if ($c.Count -ge 2) { "cpu during flood: {0:N0}% of one core" -f (100 * ($c[-1].cpu - $c[0].cpu) / ($c[-1].t - $c[0].t)) }
"WM_NULL round-trip during flood: " + (Stats ($flood | ForEach-Object { $_.ping }))
"SetWindowPos (drag step) during flood: " + (Stats ($flood | Where-Object { $null -ne $_.move } | ForEach-Object { $_.move }))
# Idle: after the output stops.
Start-Sleep -Seconds 3
$p.Refresh(); $a = $p.TotalProcessorTime.TotalMilliseconds; Start-Sleep -Seconds 10; $p.Refresh(); $b = $p.TotalProcessorTime.TotalMilliseconds
"idle cpu after flood: {0:N3} s in 10 s" -f (($b - $a) / 1000.0)
"working set: {0:N0} MB, private: {1:N0} MB" -f ($p.WorkingSet64 / 1MB), ($p.PrivateMemorySize64 / 1MB)
$r = New-Object P+RECT; [P]::GetWindowRect($h, [ref]$r) | Out-Null
$bmp = New-Object System.Drawing.Bitmap ($r.Right - $r.Left), ($r.Bottom - $r.Top)
$g = [System.Drawing.Graphics]::FromImage($bmp); $hdc = $g.GetHdc()
[P]::PrintWindow($h, $hdc, 2) | Out-Null
$g.ReleaseHdc($hdc); $g.Dispose(); $bmp.Save("$OutDir\flood.png"); $bmp.Dispose()
Stop-Process -Id $p.Id -Confirm:$false -ErrorAction SilentlyContinue
"flood window (unix ms): $fs $fe"
