<#
.SYNOPSIS
    Detects which distributed-computing frameworks exist on this machine and reports
    their versions. READ-ONLY: it never installs, upgrades or configures anything.

.DESCRIPTION
    Mesh-Compute reaches Hadoop / Spark / Ray / Docker through adapters that shell out
    to the real CLIs. This script answers the only question an adapter needs first:
    "is the CLI here, and which version is it?"

    Every check is a `Get-Command` plus a version probe with a hard timeout, so a
    broken or hanging install cannot stall the report.

.PARAMETER Json
    Emit machine-readable JSON instead of the table (for adapters and CI).

.PARAMETER FailOnMissing
    Exit 1 if any tool in the core set is MISSING. Default exit code is always 0.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\scripts\check-frameworks.ps1

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\scripts\check-frameworks.ps1 -Json

.NOTES
    Verified on: Windows 11, Intel Core 5 210H, 16 GB RAM, no discrete GPU.
    Result on that host (2026-11-17): java AVAILABLE, everything else MISSING.
#>
[CmdletBinding()]
param(
    [switch] $Json,
    [switch] $FailOnMissing
)

Set-StrictMode -Version 2.0
$ErrorActionPreference = 'Stop'

function Quote-Arg {
    param([string] $Value)
    if ($Value -match '[\s"]') { return '"' + ($Value -replace '"', '\"') + '"' }
    return $Value
}

# Run a process, capture stdout+stderr, enforce a timeout.
function Invoke-Capture {
    param(
        [string]   $FilePath,
        [string[]] $Arguments,
        [int]      $TimeoutMs = 15000
    )

    $argLine = (($Arguments | ForEach-Object { Quote-Arg ([string]$_) }) -join ' ')
    $ext = [System.IO.Path]::GetExtension($FilePath).ToLowerInvariant()
    $fileName = $FilePath
    if ($ext -eq '.cmd' -or $ext -eq '.bat') {
        # .cmd/.bat shims cannot be started directly with UseShellExecute = false
        $fileName = $env:ComSpec
        $argLine = '/c "' + (Quote-Arg $FilePath) + ' ' + $argLine + '"'
    }

    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName               = $fileName
    $psi.Arguments              = $argLine
    $psi.UseShellExecute        = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError  = $true
    $psi.CreateNoWindow         = $true

    try {
        $p = New-Object System.Diagnostics.Process
        $p.StartInfo = $psi
        [void]$p.Start()
        $outTask = $p.StandardOutput.ReadToEndAsync()
        $errTask = $p.StandardError.ReadToEndAsync()
        if (-not $p.WaitForExit($TimeoutMs)) {
            try { $p.Kill() } catch { }
            return [pscustomobject]@{ TimedOut = $true; ExitCode = -1; Output = '' }
        }
        $text = (($outTask.Result, $errTask.Result) -join "`n")
        return [pscustomobject]@{ TimedOut = $false; ExitCode = $p.ExitCode; Output = $text }
    } catch {
        return [pscustomobject]@{ TimedOut = $false; ExitCode = -1; Output = $_.Exception.Message }
    }
}

function Get-FirstVersionLine {
    param([string] $Text)
    if (-not $Text) { return '' }
    # @() matters: a single-line result would otherwise unroll to a string and
    # $lines[0] would return one character.
    $lines = @($Text -split "`r?`n" | Where-Object { $_.Trim() -ne '' })
    if ($lines.Count -eq 0) { return '' }
    return ([string]$lines[0]).Trim()
}

# ---------------------------------------------------------------------------
# Tool definitions. Each probe returns a version string, or $null.
# ---------------------------------------------------------------------------
function Get-JavaVersion {
    param([string] $Path)
    $r = Invoke-Capture -FilePath $Path -Arguments @('-version')
    $line = Get-FirstVersionLine $r.Output
    $line = $line -replace '^openjdk version ', ''
    $line = $line -replace '^java version ', ''
    $line = $line -replace '"', ''
    return $line.Trim()
}

function Get-SparkVersion {
    param([string] $Path)
    $r = Invoke-Capture -FilePath $Path -Arguments @('--version') -TimeoutMs 60000
    $line = ($r.Output -split "`r?`n" | Where-Object { $_ -match 'version' } | Select-Object -First 1)
    if (-not $line) { $line = Get-FirstVersionLine $r.Output }
    return ("$line").Trim()
}

function Get-PySparkVersion {
    param([string] $Path)
    $r = Invoke-Capture -FilePath $Path -Arguments @('--version') -TimeoutMs 60000
    $line = ($r.Output -split "`r?`n" | Where-Object { $_ -match 'version' } | Select-Object -First 1)
    if (-not $line) { $line = Get-FirstVersionLine $r.Output }
    return ("$line").Trim()
}

function Get-RayVersion {
    param([string] $Path)
    $r = Invoke-Capture -FilePath $Path -Arguments @('--version') -TimeoutMs 30000
    return (Get-FirstVersionLine $r.Output)
}

function Get-HadoopVersion {
    param([string] $Path)
    $r = Invoke-Capture -FilePath $Path -Arguments @('version') -TimeoutMs 60000
    $line = ($r.Output -split "`r?`n" | Where-Object { $_ -match 'Hadoop' } | Select-Object -First 1)
    if (-not $line) { $line = Get-FirstVersionLine $r.Output }
    return ("$line").Trim()
}

function Get-DockerVersion {
    param([string] $Path)
    # Client version always works; the daemon may not be running.
    $client = Invoke-Capture -FilePath $Path -Arguments @('--version') -TimeoutMs 20000
    $server = Invoke-Capture -FilePath $Path -Arguments @('version','--format','{{.Server.Version}}') -TimeoutMs 15000
    $c = (Get-FirstVersionLine $client.Output)
    if ($server.ExitCode -eq 0 -and $server.Output -and $server.Output.Trim() -match '^\d') {
        return ("{0} (daemon {1})" -f $c, $server.Output.Trim())
    }
    return ("{0} (daemon not reachable)" -f $c)
}

function Get-NvidiaVersion {
    param([string] $Path)
    $r = Invoke-Capture -FilePath $Path -Arguments @('--query-gpu=name,driver_version','--format=csv,noheader') -TimeoutMs 20000
    if ($r.ExitCode -eq 0 -and $r.Output.Trim()) {
        return (Get-FirstVersionLine $r.Output)
    }
    return (Get-FirstVersionLine $r.Output)
}

# Name, executable name(s), version probe, whether it belongs to the core matrix.
$tools = @(
    @{ Name = 'java';        Exe = @('java');         Probe = 'Get-JavaVersion';    Core = $true;
       Install = 'winget install --id EclipseAdoptium.Temurin.21.JDK -e' }
    @{ Name = 'spark-submit';Exe = @('spark-submit'); Probe = 'Get-SparkVersion';   Core = $true;
       Install = 'winget install --id Apache.Spark -e  (or install Spark manually + set SPARK_HOME)' }
    @{ Name = 'pyspark';     Exe = @('pyspark');      Probe = 'Get-PySparkVersion'; Core = $true;
       Install = 'pip install pyspark' }
    @{ Name = 'ray';         Exe = @('ray');          Probe = 'Get-RayVersion';     Core = $true;
       Install = 'pip install "ray[default]"' }
    @{ Name = 'hadoop';      Exe = @('hadoop');       Probe = 'Get-HadoopVersion';  Core = $true;
       Install = 'manual install (Apache binary tarball) + HADOOP_HOME' }
    @{ Name = 'docker';      Exe = @('docker');       Probe = 'Get-DockerVersion';  Core = $true;
       Install = 'winget install --id Docker.DockerDesktop -e' }
    @{ Name = 'nvidia-smi';  Exe = @('nvidia-smi');   Probe = 'Get-NvidiaVersion';  Core = $true;
       Install = 'comes with the NVIDIA driver' }
)

# Context extras: useful for the other Mesh-Compute adapters, not part of the matrix.
$extras = @(
    @{ Name = 'adb';          Exe = @('adb');          Probe = 'Get-FirstVersionLineProbe' }
    @{ Name = 'scrcpy';       Exe = @('scrcpy');       Probe = 'Get-FirstVersionLineProbe' }
    @{ Name = 'llama-server'; Exe = @('llama-server'); Probe = 'Get-FirstVersionLineProbe' }
    @{ Name = 'python';       Exe = @('python');       Probe = 'Get-FirstVersionLineProbe' }
    @{ Name = 'node';         Exe = @('node');         Probe = 'Get-FirstVersionLineProbe' }
    @{ Name = 'ffmpeg';       Exe = @('ffmpeg');       Probe = 'Get-FirstVersionLineProbe' }
)

function Get-FirstVersionLineProbe {
    param([string] $Path)
    $r = Invoke-Capture -FilePath $Path -Arguments @('--version') -TimeoutMs 15000
    return (Get-FirstVersionLine $r.Output)
}

function Resolve-And-Probe {
    param([hashtable] $Tool)

    $resolved = $null
    foreach ($name in $Tool.Exe) {
        $cmd = Get-Command $name -ErrorAction SilentlyContinue
        if ($cmd) { $resolved = $cmd; break }
    }

    if (-not $resolved) {
        return [pscustomobject]@{
            Name = $Tool.Name; Status = 'MISSING'; Version = ''; Path = ''; Note = 'not on PATH'
        }
    }

    $path = $resolved.Source
    if (-not $path) { $path = $resolved.Definition }

    $version = ''
    $note = ''
    try {
        $version = & $Tool.Probe -Path $path
        if (-not $version) { $note = 'version probe returned nothing' }
    } catch {
        $note = "probe failed: $($_.Exception.Message)"
    }

    return [pscustomobject]@{
        Name    = $Tool.Name
        Status  = 'AVAILABLE'
        Version = ("$version").Trim()
        Path    = $path
        Note    = $note
    }
}

# ---------------------------------------------------------------------------
# Run the probes
# ---------------------------------------------------------------------------
$coreRows = foreach ($t in $tools) { Resolve-And-Probe -Tool $t }
$extraRows = foreach ($t in $extras) { Resolve-And-Probe -Tool $t }

$coreMissing = @($coreRows | Where-Object { $_.Status -eq 'MISSING' })

if ($Json) {
    $payload = [pscustomobject]@{
        generated_at = (Get-Date).ToString('o')
        host = $env:COMPUTERNAME
        os = [System.Environment]::OSVersion.VersionString
        powershell = $PSVersionTable.PSVersion.ToString()
        core = @($coreRows)
        extras = @($extraRows)
        summary = [pscustomobject]@{
            core_total   = @($coreRows).Count
            core_present = (@($coreRows).Count - $coreMissing.Count)
            core_missing = $coreMissing.Count
            missing      = @($coreMissing | ForEach-Object { $_.Name })
        }
    }
    $payload | ConvertTo-Json -Depth 6
    if ($FailOnMissing -and $coreMissing.Count -gt 0) { exit 1 }
    exit 0
}

# ---------------------------------------------------------------------------
# Console report
# ---------------------------------------------------------------------------
Write-Host ''
Write-Host 'Mesh-Compute :: framework capability check' -ForegroundColor Cyan
Write-Host ('Host: {0}   {1}' -f $env:COMPUTERNAME, [System.Environment]::OSVersion.VersionString) -ForegroundColor DarkGray
Write-Host 'Read-only: nothing is installed, upgraded or configured.' -ForegroundColor DarkGray
Write-Host ''

$fmt = '  {0,-14} {1,-11} {2,-46} {3}'
Write-Host ($fmt -f 'TOOL', 'STATUS', 'VERSION', 'PATH')
Write-Host ('  ' + ('-' * 100)) -ForegroundColor DarkGray

foreach ($row in @($coreRows)) {
    if ($row.Status -eq 'AVAILABLE') {
        $color = 'Green'
        $ver = if ($row.Version.Length -gt 44) { $row.Version.Substring(0, 44) + '..' } else { $row.Version }
        Write-Host ($fmt -f $row.Name, '[AVAILABLE]', $ver, $row.Path) -ForegroundColor $color
    } else {
        Write-Host ($fmt -f $row.Name, '[MISSING]  ', '', '') -ForegroundColor Red
    }
}

Write-Host ''
Write-Host '  Context extras (not part of the parity matrix)' -ForegroundColor Cyan
foreach ($row in @($extraRows)) {
    $status = if ($row.Status -eq 'AVAILABLE') { '[AVAILABLE]' } else { '[MISSING]  ' }
    $ver = if ($row.Version.Length -gt 44) { $row.Version.Substring(0, 44) + '..' } else { $row.Version }
    if ($row.Status -eq 'AVAILABLE') {
        Write-Host ($fmt -f $row.Name, $status, $ver, $row.Path) -ForegroundColor Green
    } else {
        Write-Host ($fmt -f $row.Name, $status, '', '') -ForegroundColor DarkGray
    }
}

Write-Host ''
if ($coreMissing.Count -eq 0) {
    Write-Host ('All {0} core tools are available.' -f @($coreRows).Count) -ForegroundColor Green
} else {
    Write-Host ('{0} of {1} core tools are MISSING: {2}' -f $coreMissing.Count, @($coreRows).Count, (($coreMissing | ForEach-Object { $_.Name }) -join ', ')) -ForegroundColor Yellow
    Write-Host ''
    Write-Host 'Install hints (not run for you):' -ForegroundColor Gray
    foreach ($m in $coreMissing) {
        $hint = ($tools | Where-Object { $_.Name -eq $m.Name } | Select-Object -First 1).Install
        if ($hint) { Write-Host ('  {0,-13} {1}' -f $m.Name, $hint) -ForegroundColor DarkGray }
    }
}

Write-Host ''
Write-Host 'What this means for Mesh-Compute:' -ForegroundColor Cyan
Write-Host '  * A framework can be driven by an adapter only if its CLI is AVAILABLE here.' -ForegroundColor Gray
Write-Host '  * MISSING means the adapter cannot run on this host yet - Mesh-Compute does not' -ForegroundColor Gray
Write-Host '    embed or reimplement these engines.' -ForegroundColor Gray
Write-Host '  * Re-run with -Json to hand the result to an adapter.' -ForegroundColor Gray
Write-Host ''

if ($FailOnMissing -and $coreMissing.Count -gt 0) { exit 1 }
exit 0
