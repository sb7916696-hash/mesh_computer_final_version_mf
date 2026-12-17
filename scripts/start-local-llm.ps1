<#
.SYNOPSIS
    Starts the local llama.cpp model server used by Mesh-Compute on this host.

.DESCRIPTION
    Launches `llama-server.exe` (installed with WinGet package ggml.llamacpp) with the
    real model on disk, `C:\models\Qwen3-4B-Q4_K_M.gguf`, bound to loopback only.

    Design rules:
      * The llama-server.exe path is resolved dynamically from the WinGet package
        directory. No versioned path is hardcoded.
      * If the port is already in use the script REFUSES to start a second instance
        and prints who owns the port. Pass -StopExisting to stop a previous
        llama-server that owns the port (nothing else is ever killed).
      * Everything the server prints goes to one log file.

.PARAMETER StopExisting
    If the port is already held by a `llama-server` process, stop it first.
    Any other process holding the port is never killed; the script just refuses.

.PARAMETER DryRun
    Resolve everything, print the exact command line and exit without starting.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\scripts\start-local-llm.ps1

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\scripts\start-local-llm.ps1 -StopExisting

.NOTES
    Verified on: Windows 11, Intel Core 5 210H, 16 GB RAM, no discrete GPU.
    llama-server.exe 0.4.1-dev (build 10991) from WinGet package ggml.llamacpp.
#>
[CmdletBinding()]
param(
    [string] $ModelPath     = 'C:\models\Qwen3-4B-Q4_K_M.gguf',
    [int]    $Port          = 11434,
    [string] $BindHost      = '127.0.0.1',
    [string] $ApiKey        = 'mesh-local-key',
    [int]    $Ctx           = 4096,
    [int]    $Threads       = 8,
    [int]    $GpuLayers     = 0,
    [string] $LogPath       = 'C:\Users\sb791\AppData\Local\Temp\opencode\llama-server.log',
    [int]    $ReadyTimeoutSec = 180,
    [string[]] $ExtraArgs   = @(),
    [switch] $StopExisting,
    [switch] $DryRun
)

Set-StrictMode -Version 2.0
$ErrorActionPreference = 'Stop'

function Write-Step { param([string]$Text) Write-Host "[..] $Text" -ForegroundColor Cyan }
function Write-Ok   { param([string]$Text) Write-Host "[ok] $Text" -ForegroundColor Green }
function Write-Warn { param([string]$Text) Write-Host "[!!] $Text" -ForegroundColor Yellow }
function Write-Bad  { param([string]$Text) Write-Host "[XX] $Text" -ForegroundColor Red }

function Quote-Arg {
    param([string] $Value)
    if ($Value -match '[\s"]') { return '"' + ($Value -replace '"', '\"') + '"' }
    return $Value
}

# ---------------------------------------------------------------------------
# 1. Resolve llama-server.exe from the WinGet package directory
# ---------------------------------------------------------------------------
function Resolve-LlamaServer {
    $onPath = Get-Command 'llama-server' -ErrorAction SilentlyContinue
    if ($onPath -and $onPath.Source -and (Test-Path -LiteralPath $onPath.Source)) {
        return $onPath.Source
    }

    $roots = @(
        (Join-Path $env:LOCALAPPDATA 'Microsoft\WinGet\Packages'),
        (Join-Path $env:ProgramFiles 'WinGet\Packages')
    )

    $found = @()
    foreach ($root in $roots) {
        if (-not (Test-Path -LiteralPath $root)) { continue }
        $pkgDirs = Get-ChildItem -LiteralPath $root -Directory -ErrorAction SilentlyContinue |
                   Where-Object { $_.Name -like 'ggml.llamacpp*' }
        foreach ($pkg in $pkgDirs) {
            $exe = Get-ChildItem -LiteralPath $pkg.FullName -Recurse -Filter 'llama-server.exe' -File -ErrorAction SilentlyContinue |
                   Select-Object -First 1
            if ($exe) { $found += $exe }
        }
    }
    if ($found.Count -eq 0) { return $null }

    # Newest build wins when several WinGet versions are left behind.
    return ($found | Sort-Object LastWriteTime -Descending | Select-Object -First 1).FullName
}

Write-Step 'Resolving llama-server.exe (WinGet package ggml.llamacpp)'
$llamaServer = Resolve-LlamaServer
if (-not $llamaServer) {
    Write-Bad 'llama-server.exe was not found.'
    Write-Host '      Install it with:  winget install --id ggml.llamacpp -e'
    Write-Host '      Then re-run this script.'
    exit 2
}
Write-Ok "llama-server.exe -> $llamaServer"

try {
    # 2>&1 turns stderr into error records; native --version output would then be
    # treated as fatal under $ErrorActionPreference = 'Stop'.
    $previousEap = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    $versionText = (& $llamaServer --version 2>&1 | Out-String)
    $ErrorActionPreference = $previousEap
    $versionLine = @($versionText -split "`r?`n" | Where-Object { $_ -match 'version' }) | Select-Object -First 1
    if (-not $versionLine) {
        $versionLine = @($versionText -split "`r?`n" | Where-Object { $_.Trim() -ne '' }) | Select-Object -First 1
    }
    $versionLine = ([string]$versionLine) -replace '^llama-server\.exe\s*:\s*', ''
    Write-Ok ("version: " + $versionLine.Trim())
} catch {
    Write-Warn "could not read --version: $($_.Exception.Message)"
}

# ---------------------------------------------------------------------------
# 2. Validate the model file
# ---------------------------------------------------------------------------
Write-Step 'Checking the model file'
if (-not (Test-Path -LiteralPath $ModelPath)) {
    Write-Bad "model not found: $ModelPath"
    exit 2
}
$modelItem = Get-Item -LiteralPath $ModelPath
Write-Ok ("model: {0} ({1:N2} GB)" -f $modelItem.FullName, ($modelItem.Length / 1GB))

# ---------------------------------------------------------------------------
# 3. Port check - refuse to start a second server
# ---------------------------------------------------------------------------
Write-Step "Checking whether port $Port is free"
$listener = $null
try {
    $listener = Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue |
                Select-Object -First 1
} catch {
    $listener = $null
}

if ($listener) {
    $owner = Get-Process -Id $listener.OwningProcess -ErrorAction SilentlyContinue
    $ownerName = if ($owner) { $owner.ProcessName } else { 'unknown' }
    Write-Bad ("port {0} is already in use by {1} (PID {2})" -f $Port, $ownerName, $listener.OwningProcess)

    $healthy = $false
    try {
        $health = Invoke-WebRequest -Uri ("http://{0}:{1}/health" -f $BindHost, $Port) `
                                    -UseBasicParsing -TimeoutSec 4
        $healthy = ($health.StatusCode -eq 200)
    } catch { $healthy = $false }

    if ($healthy) {
        Write-Host '      That instance answers /health, so a model server is already running.' -ForegroundColor Gray
        Write-Host ("      Check it with:  curl.exe -s -H `"Authorization: Bearer {0}`" http://{1}:{2}/v1/models" -f $ApiKey, $BindHost, $Port) -ForegroundColor Gray
    }

    if (-not $StopExisting) {
        Write-Host ''
        Write-Warn 'Refusing to start a second llama-server on the same port.'
        Write-Host '      Re-use the running one, or re-run with -StopExisting to replace it.' -ForegroundColor Gray
        exit 3
    }

    if ($ownerName -ne 'llama-server') {
        Write-Bad "refusing to stop '$ownerName': only a llama-server process will be stopped."
        exit 3
    }

    Write-Warn "-StopExisting given: stopping llama-server PID $($listener.OwningProcess)"
    Stop-Process -Id $listener.OwningProcess -Force -ErrorAction SilentlyContinue
    $waited = 0
    while ($waited -lt 30) {
        Start-Sleep -Milliseconds 500
        $waited++
        $still = Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue
        if (-not $still) { break }
    }
    if (Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue) {
        Write-Bad "port $Port is still held after stopping the old server"
        exit 3
    }
    Write-Ok "port $Port is free"
} else {
    Write-Ok "port $Port is free"
}

# ---------------------------------------------------------------------------
# 4. Build the command line
# ---------------------------------------------------------------------------
$argParts = @(
    '--model',  (Quote-Arg $ModelPath),
    '--host',   (Quote-Arg $BindHost),
    '--port',   $Port,
    '-c',       $Ctx,
    '-t',       $Threads,
    '-ngl',     $GpuLayers,
    '--api-key',(Quote-Arg $ApiKey)
)
foreach ($extra in $ExtraArgs) {
    if ($extra -and $extra.Trim() -ne '') { $argParts += (Quote-Arg $extra) }
}
$argLine = ($argParts | ForEach-Object { [string]$_ }) -join ' '

$logDir = Split-Path -Parent $LogPath
if ($logDir -and -not (Test-Path -LiteralPath $logDir)) {
    New-Item -ItemType Directory -Path $logDir -Force | Out-Null
}

# cmd keeps stdout+stderr in a single file; Start-Process cannot redirect both to one.
$cmdLine = '/s /c "' + (Quote-Arg $llamaServer) + ' ' + $argLine + ' >> "' + $LogPath + '" 2>&1"'

Write-Host ''
Write-Host 'Command line:' -ForegroundColor Gray
Write-Host "  $llamaServer $argLine" -ForegroundColor White
Write-Host "Log file:    $LogPath" -ForegroundColor Gray

if ($DryRun) {
    Write-Host ''
    Write-Ok 'DryRun: nothing was started.'
    if (Test-Path -LiteralPath $LogPath) {
        Write-Host ("      (existing log: {0:N0} bytes)" -f (Get-Item -LiteralPath $LogPath).Length) -ForegroundColor Gray
    }
    exit 0
}

# ---------------------------------------------------------------------------
# 5. Start it
# ---------------------------------------------------------------------------
Write-Step 'Starting llama-server'
if (Test-Path -LiteralPath $LogPath) {
    $archive = [System.IO.Path]::ChangeExtension($LogPath, '.previous.log')
    Move-Item -LiteralPath $LogPath -Destination $archive -Force -ErrorAction SilentlyContinue
    Write-Host "      previous log rotated to $archive" -ForegroundColor Gray
}

try {
    # Start-Process creates a separate (hidden) console, so the detached server
    # does not inherit and hold this script's stdout pipe open.
    $launcher = Start-Process -FilePath $env:ComSpec -ArgumentList $cmdLine `
                              -WindowStyle Hidden -PassThru -ErrorAction Stop
} catch {
    Write-Bad "could not start llama-server: $($_.Exception.Message)"
    exit 4
}

# ---------------------------------------------------------------------------
# 6. Wait for readiness
# ---------------------------------------------------------------------------
Write-Step "Waiting up to $ReadyTimeoutSec s for the server to answer"
$healthUrl = "http://{0}:{1}/health" -f $BindHost, $Port
$ready = $false
$elapsed = 0
while ($elapsed -lt ($ReadyTimeoutSec * 1000)) {
    Start-Sleep -Milliseconds 750
    $elapsed += 750
    $srv = Get-Process -Name 'llama-server' -ErrorAction SilentlyContinue
    if (-not $srv) {
        Write-Bad 'llama-server exited during start-up.'
        if (Test-Path -LiteralPath $LogPath) {
            Write-Host '--- last 25 log lines ---' -ForegroundColor Gray
            Get-Content -LiteralPath $LogPath -Tail 25 | ForEach-Object { Write-Host "  $_" -ForegroundColor DarkGray }
        }
        exit 4
    }
    try {
        $r = Invoke-WebRequest -Uri $healthUrl -UseBasicParsing -TimeoutSec 3
        if ($r.StatusCode -eq 200) { $ready = $true; break }
    } catch { }
}

Write-Host ''
if ($ready) {
    Write-Ok ("server is up after {0:N1} s" -f ($elapsed / 1000.0))
} else {
    Write-Warn "server did not answer /health within $ReadyTimeoutSec s (it may still be loading)."
}

# ---------------------------------------------------------------------------
# 7. Print the checks the user should run
# ---------------------------------------------------------------------------
$proc = Get-Process -Name 'llama-server' -ErrorAction SilentlyContinue | Select-Object -First 1
if ($proc) {
    Write-Ok ("llama-server PID {0}, working set {1:N0} MB" -f $proc.Id, ($proc.WorkingSet64 / 1MB))
}

Write-Host ''
Write-Host 'Health URL:' -ForegroundColor Cyan
Write-Host "  $healthUrl"
Write-Host ''
Write-Host 'OpenAI-compatible base URL:' -ForegroundColor Cyan
Write-Host ("  http://{0}:{1}/v1" -f $BindHost, $Port)
Write-Host ("  API key: {0}" -f $ApiKey) -ForegroundColor Gray
Write-Host ''
Write-Host 'Verify with curl.exe:' -ForegroundColor Cyan
Write-Host ("  curl.exe -s -H `"Authorization: Bearer {0}`" {1}/v1/models" -f $ApiKey, ("http://{0}:{1}" -f $BindHost, $Port))

Write-Host ''
Write-Step 'Running the /v1/models check now'
try {
    $models = & curl.exe -s -H "Authorization: Bearer $ApiKey" (("http://{0}:{1}/v1/models" -f $BindHost, $Port)) 2>&1
    Write-Host "  $models" -ForegroundColor DarkGray
    if ("$models" -match '"id"') {
        Write-Ok 'model listing returned successfully'
    } else {
        Write-Warn 'the response did not contain a model id - check the log'
    }
} catch {
    Write-Warn "curl check failed: $($_.Exception.Message)"
}

Write-Host ''
Write-Host 'Notes' -ForegroundColor Cyan
Write-Host '  * This server is loopback-only. Mesh-Compute on the same host can reach it;' -ForegroundColor Gray
Write-Host '    LAN devices cannot, by design.' -ForegroundColor Gray
Write-Host '  * Windows 11 may terminate llama-server with a RADAR_PRE_LEAK_64 report' -ForegroundColor Gray
Write-Host '    (a false-positive memory-leak heuristic). Check for it with:' -ForegroundColor Gray
Write-Host "      Get-WinEvent -LogName Application -MaxEvents 50 | Where-Object { `$_.Message -match 'llama-server' }" -ForegroundColor DarkGray
Write-Host ("  * Full server output: {0}" -f $LogPath) -ForegroundColor Gray
Write-Host ''
