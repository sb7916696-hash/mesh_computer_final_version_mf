<#
.SYNOPSIS
    Phase 0 end-to-end verification and demo script for Mesh-Compute v2.

.DESCRIPTION
    Builds (unless -SkipBuild) and launches an isolated `mesh-agent` instance
    using a temporary data directory and loopback port, then verifies:
      1. `GET /v1/health` and `GET /v1/status` (including v2 safety defaults)
      2. `POST /v1/decide` dry-run local and memory-reserve offload decisions
      3. Backward-compatible `mesh run` execution over loopback
      4. `GET /v1/decisions` decision log ("why was this offloaded?")
      5. `GET /v1/coverage` strategy breakdown (remote/chunk/gateway/stream/relief/ignored/local)
      6. `POST /v1/pause` + `POST /v1/resume` observe-only safe-mode gating
      7. `mesh panic` CLI subcommand -> `POST /v1/panic` kill switch + audit log

.PARAMETER Port
    Loopback control port for the demo agent (default: 0 = auto-pick free port).

.PARAMETER SkipBuild
    Skip `cargo build -p mesh-agent -p mesh-cli`.

.PARAMETER RunTests
    Also run `cargo test -p mesh-agent -p mesh-daemon -p mesh-cli --lib --bins`.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\scripts\demos\phase0-verify.ps1
#>
[CmdletBinding()]
param(
    [int] $Port = 0,
    [switch] $SkipBuild,
    [switch] $RunTests
)

Set-StrictMode -Version 2.0
$ErrorActionPreference = 'Stop'

$RepoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)

function Get-FreeTcpPort {
    $listener = New-Object System.Net.Sockets.TcpListener([System.Net.IPAddress]::Loopback, 0)
    $listener.Start()
    $free = $listener.LocalEndpoint.Port
    $listener.Stop()
    return $free
}

function Assert-True {
    param(
        [bool] $Condition,
        [string] $Message
    )
    if (-not $Condition) {
        throw "Assertion failed: $Message"
    }
}

Write-Host ''
Write-Host '=== Mesh-Compute v2 :: Phase 0 Verification Demo ===' -ForegroundColor Cyan
Write-Host "Repo: $RepoRoot" -ForegroundColor DarkGray

if ($RunTests) {
    Write-Host '[0/8] Running Rust test suites (mesh-agent, mesh-daemon, mesh-cli)...' -ForegroundColor Yellow
    Push-Location $RepoRoot
    try {
        & cargo test -p mesh-agent -p mesh-daemon -p mesh-cli --lib --bins
        if ($LASTEXITCODE -ne 0) { throw "cargo test failed with exit code $LASTEXITCODE" }
    } finally {
        Pop-Location
    }
}

if (-not $SkipBuild) {
    Write-Host '[1/8] Building mesh-agent and mesh-cli...' -ForegroundColor Yellow
    Push-Location $RepoRoot
    try {
        & cargo build -p mesh-agent -p mesh-cli
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE" }
    } finally {
        Pop-Location
    }
} else {
    Write-Host '[1/8] Skipping build (-SkipBuild)...' -ForegroundColor DarkGray
}

$AgentExe = Join-Path $RepoRoot 'target\debug\mesh-agent.exe'
$CliExe   = Join-Path $RepoRoot 'target\debug\mesh.exe'
Assert-True (Test-Path $AgentExe) "Missing $AgentExe"
Assert-True (Test-Path $CliExe) "Missing $CliExe"

if ($Port -eq 0) {
    $Port = Get-FreeTcpPort
}
$BaseUrl = "http://127.0.0.1:$Port"
$TempDir = Join-Path $env:TEMP ("mesh-phase0-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $TempDir -Force | Out-Null

$AgentProc = $null
try {
    Write-Host "[2/8] Starting mesh-agent on $BaseUrl (data_dir=$TempDir)..." -ForegroundColor Yellow
    $AgentStdout = Join-Path $TempDir 'agent.stdout.log'
    $AgentStderr = Join-Path $TempDir 'agent.stderr.log'
    $AgentProc = Start-Process -FilePath $AgentExe `
        -ArgumentList @('--data-dir', $TempDir, '--control-port', "$Port", '--no-worker-loop') `
        -RedirectStandardOutput $AgentStdout `
        -RedirectStandardError $AgentStderr `
        -PassThru -NoNewWindow

    $ready = $false
    for ($i = 0; $i -lt 60; $i++) {
        if ($AgentProc.HasExited) {
            $errText = if (Test-Path $AgentStderr) { Get-Content $AgentStderr -Raw } else { '' }
            throw "mesh-agent exited prematurely ($($AgentProc.ExitCode)): $errText"
        }
        try {
            $health = Invoke-RestMethod -Uri "$BaseUrl/v1/health" -Method Get -TimeoutSec 2
            if ($health.ok -eq $true) {
                $ready = $true
                break
            }
        } catch {
            Start-Sleep -Milliseconds 250
        }
    }
    Assert-True $ready "Timed out waiting for $BaseUrl/v1/health"

    $IdentityPath = Join-Path $TempDir 'identity.json'
    Assert-True (Test-Path $IdentityPath) "Missing $IdentityPath"
    $Identity = Get-Content $IdentityPath -Raw | ConvertFrom-Json
    $Headers = @{ Authorization = "Bearer $($Identity.control_token)" }

    Write-Host '[3/8] Checking GET /v1/status & v2 safety defaults...' -ForegroundColor Yellow
    $Status = Invoke-RestMethod -Uri "$BaseUrl/v1/status" -Headers $Headers -Method Get
    Assert-True ($Status.control_port -eq $Port) "Expected control_port $Port, got $($Status.control_port)"
    Assert-True ($Status.safety.fail_open -eq $true) 'Expected safety.fail_open = true'
    Assert-True ($Status.safety.crash_loop_disable -eq $true) 'Expected safety.crash_loop_disable = true'
    Write-Host "      node_id=$($Status.node_id) mode=$($Status.safety.mode)" -ForegroundColor Green

    Write-Host '[4/8] Testing POST /v1/decide (local vs memory-reserve offload)...' -ForegroundColor Yellow
    $DecideLocal = Invoke-RestMethod -Uri "$BaseUrl/v1/decide" -Headers $Headers -Method Post -ContentType 'application/json' -Body (@{
        program = 'python'
        memory_bytes = 268435456
        cpu_millis = 500
    } | ConvertTo-Json)
    Assert-True ($DecideLocal.action -eq 'local') "Expected local action, got $($DecideLocal.action)"
    Assert-True ($DecideLocal.reasons[0].code -eq 'FITS_LOCAL_HEADROOM') "Expected FITS_LOCAL_HEADROOM, got $($DecideLocal.reasons[0].code)"

    $DecideOffload = Invoke-RestMethod -Uri "$BaseUrl/v1/decide" -Headers $Headers -Method Post -ContentType 'application/json' -Body (@{
        program = 'blender'
        memory_bytes = 549755813888
        cpu_millis = 1000
    } | ConvertTo-Json)
    Assert-True ($DecideOffload.action -eq 'remote') "Expected remote action, got $($DecideOffload.action)"
    Assert-True ($DecideOffload.constraint -eq 'memory') "Expected memory constraint, got $($DecideOffload.constraint)"
    Assert-True ($DecideOffload.reasons[0].code -eq 'MEMORY_PRESSURE') "Expected MEMORY_PRESSURE, got $($DecideOffload.reasons[0].code)"
    Write-Host "      local=$($DecideLocal.reasons[0].code) offload=$($DecideOffload.reasons[0].code)" -ForegroundColor Green

    Write-Host '[5/8] Running backward-compatible `mesh run`...' -ForegroundColor Yellow
    $RunOutput = & $CliExe --port $Port --data-dir $TempDir run -- cmd /C echo phase0-ok
    if ($LASTEXITCODE -ne 0) { throw "mesh run exited with $LASTEXITCODE" }
    Assert-True (($RunOutput -join "`n") -match 'phase0-ok') "Expected phase0-ok in mesh run output, got: $RunOutput"
    Write-Host '      mesh run output: phase0-ok' -ForegroundColor Green

    Write-Host '[6/8] Checking GET /v1/decisions & GET /v1/coverage...' -ForegroundColor Yellow
    $Decisions = Invoke-RestMethod -Uri "$BaseUrl/v1/decisions?limit=10" -Headers $Headers -Method Get
    Assert-True ($Decisions.count -ge 3) "Expected at least 3 decisions, got $($Decisions.count)"
    $Coverage = Invoke-RestMethod -Uri "$BaseUrl/v1/coverage" -Headers $Headers -Method Get
    Assert-True ($Coverage.total -ge 1) "Expected coverage.total >= 1, got $($Coverage.total)"
    Assert-True ($Coverage.local -ge 1) "Expected coverage.local >= 1, got $($Coverage.local)"
    Write-Host "      decisions=$($Decisions.count) coverage_total=$($Coverage.total) local=$($Coverage.local)" -ForegroundColor Green

    Write-Host '[7/8] Testing POST /v1/pause & POST /v1/resume (observe-only gating)...' -ForegroundColor Yellow
    $Paused = Invoke-RestMethod -Uri "$BaseUrl/v1/pause" -Headers $Headers -Method Post
    Assert-True ($Paused.paused -eq $true -and $Paused.observe_only -eq $true) 'Expected paused & observe_only'
    $DecidePaused = Invoke-RestMethod -Uri "$BaseUrl/v1/decide" -Headers $Headers -Method Post -ContentType 'application/json' -Body (@{
        program = 'blender'
        memory_bytes = 549755813888
    } | ConvertTo-Json)
    Assert-True ($DecidePaused.action -eq 'local') "Expected local action while paused, got $($DecidePaused.action)"
    Assert-True (@($DecidePaused.reasons | Where-Object { $_.code -eq 'SAFE_MODE_OBSERVE_ONLY' }).Count -ge 1) 'Expected SAFE_MODE_OBSERVE_ONLY reason'
    $Resumed = Invoke-RestMethod -Uri "$BaseUrl/v1/resume" -Headers $Headers -Method Post -ContentType 'application/json' -Body '{"reason":"demo resume"}'
    Assert-True ($Resumed.paused -eq $false -and $Resumed.observe_only -eq $false) 'Expected resumed active state'
    Write-Host '      pause -> SAFE_MODE_OBSERVE_ONLY -> resume verified' -ForegroundColor Green

    Write-Host '[8/8] Testing `mesh panic` CLI kill switch...' -ForegroundColor Yellow
    $PanicJson = & $CliExe --port $Port --data-dir $TempDir panic --reason 'phase0 verify' --json
    if ($LASTEXITCODE -ne 0) { throw "mesh panic exited with $LASTEXITCODE" }
    $PanicObj = ($PanicJson -join "`n") | ConvertFrom-Json
    Assert-True ($PanicObj.panic -eq $true) 'Expected panic = true'
    Assert-True ($PanicObj.observe_only -eq $true) 'Expected observe_only = true'
    Assert-True ($PanicObj.mode -eq 'panic') "Expected mode = panic, got $($PanicObj.mode)"
    Write-Host "      panic engaged: mode=$($PanicObj.mode) audit_entries=$($PanicObj.audit_log.Count)" -ForegroundColor Green

    Write-Host ''
    Write-Host 'PHASE 0 VERIFICATION PASSED' -ForegroundColor Green
    Write-Host ''
} finally {
    if ($AgentProc -and -not $AgentProc.HasExited) {
        try { Stop-Process -Id $AgentProc.Id -Force -ErrorAction SilentlyContinue } catch { }
        try { $AgentProc.WaitForExit(3000) | Out-Null } catch { }
    }
    if (Test-Path $TempDir) {
        Remove-Item -Path $TempDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
