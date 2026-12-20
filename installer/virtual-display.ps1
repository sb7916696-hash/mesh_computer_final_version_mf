# Sets up the virtual display Mesh-Compute hides streamed games on.
#   -Action install    (admin) add the driver if this PC does not have it
#   -Action configure  (signed-in user) 1280x720, touching only the screen corner
#   -Action remove     (admin) remove it, only if Mesh-Compute added it
param([ValidateSet('install', 'configure', 'remove')][string]$Action, [string]$InstallDir)
$ErrorActionPreference = 'Continue'
$vdd = Join-Path $InstallDir 'vdd'
$marker = Join-Path $vdd 'installed-by-mesh'
$log = Join-Path $env:TEMP 'mesh-virtual-display.log'
function Log($m) { "$(Get-Date -Format s) [$Action] $m" | Out-File -Append -FilePath $log }
function Present { [bool](Get-PnpDevice -Class Display -ErrorAction SilentlyContinue | Where-Object FriendlyName -eq 'Virtual Display Driver') }

if ($Action -eq 'install') {
    if (Present) { Log 'already installed'; exit 0 }
    & "$vdd\devcon.exe" install "$vdd\MttVDD.inf" 'Root\MttVDD' 2>&1 | ForEach-Object { Log $_ }
    if (Present) { New-Item -ItemType File -Path $marker -Force | Out-Null }
    exit 0
}
if ($Action -eq 'remove') {
    if (Test-Path $marker) {
        & "$vdd\devcon.exe" remove 'Root\MttVDD' 2>&1 | ForEach-Object { Log $_ }
        Remove-Item $marker -Force
    }
    exit 0
}

Add-Type @'
using System; using System.Runtime.InteropServices;
[StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)] public struct DD {
  public int cb; [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string Name;
  [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)] public string Text; public int Flags;
  [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)] public string Id;
  [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)] public string Key; }
[StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)] public struct DM {
  [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string dn; public short sv, dv, size, extra;
  public int fields, x, y, orient, fixedo; public short color, duplex, yres, tt, collate;
  [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string form; public short logpix;
  public int bpp, w, h, flags, freq, icm, intent, media, dither, r1, r2, panw, panh; }
public class U {
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern bool EnumDisplayDevicesW(string d, int i, ref DD dd, int f);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int ChangeDisplaySettingsExW(string n, ref DM m, IntPtr h, int f, IntPtr l);
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")] public static extern int GetSystemMetrics(int i); }
'@
[void][U]::SetProcessDPIAware()
function VirtualName {
    for ($i = 0; $i -lt 16; $i++) {
        $a = New-Object DD; $a.cb = 840
        if (-not [U]::EnumDisplayDevicesW([NullString]::Value, $i, [ref]$a, 0)) { break }
        $m = New-Object DD; $m.cb = 840
        if ([U]::EnumDisplayDevicesW($a.Name, 0, [ref]$m, 0) -and $m.Id -match 'MTT1337|MttVDD') { return $a.Name }
    }
}
if (-not (Present)) { Log 'driver not present'; exit 0 }
& "$env:SystemRoot\System32\DisplaySwitch.exe" /extend
$name = $null
for ($t = 0; $t -lt 20 -and -not $name; $t++) { Start-Sleep -Seconds 1; $name = VirtualName }
if (-not $name) { Log 'virtual monitor did not appear'; exit 0 }
$mode = New-Object DM; $mode.size = 220
$mode.x = [U]::GetSystemMetrics(0); $mode.y = [U]::GetSystemMetrics(1)
$mode.w = 1280; $mode.h = 720
$mode.fields = 0x180020   # width, height, position
Log "set $name to 1280x720 at $($mode.x),$($mode.y): $([U]::ChangeDisplaySettingsExW($name, [ref]$mode, [IntPtr]::Zero, 1, [IntPtr]::Zero))"
