<#
.SYNOPSIS
    Runs targeted verification demos for Mesh-Compute v2 Phases 1 through 9.

.PARAMETER Phase
    Phase number (1-9) to run, or 0 for all phases (1-9). Default: 0.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\scripts\demos\phase-demos.ps1 -Phase 3
#>
[CmdletBinding()]
param(
    [ValidateRange(0, 9)]
    [int] $Phase = 0
)

Set-StrictMode -Version 2.0
$ErrorActionPreference = 'Stop'

$RepoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)

function Invoke-CargoTest {
    param([string] $Title, [string[]] $CargoArgs)
    Write-Host "=== $Title ===" -ForegroundColor Cyan
    Push-Location $RepoRoot
    try {
        & cargo @CargoArgs
        if ($LASTEXITCODE -ne 0) {
            throw "cargo $($CargoArgs -join ' ') failed with exit code $LASTEXITCODE"
        }
    } finally {
        Pop-Location
    }
}

if ($Phase -eq 0 -or $Phase -eq 1) {
    Invoke-CargoTest 'Phase 1: Always-On Observe, Classify, Relieve' @('test', '-p', 'mesh-winplat', '-p', 'mesh-classifier')
}
if ($Phase -eq 0 -or $Phase -eq 2) {
    Invoke-CargoTest 'Phase 2: Remote Execution v1 (CAS, Profile, Exec, IFEO Launcher)' @('test', '-p', 'mesh-cas', '-p', 'mesh-profile', '-p', 'mesh-exec', '-p', 'mesh-launch')
}
if ($Phase -eq 0 -or $Phase -eq 3) {
    Invoke-CargoTest 'Phase 3: Scheduler v2 & Property Tests' @('test', '-p', 'mesh-algorithms')
    Invoke-CargoTest 'Phase 3: Discrete-Event Simulator (V2 vs Baseline)' @('test', '-p', 'mesh-sim', '--', '--nocapture')
}
if ($Phase -eq 0 -or $Phase -eq 4) {
    Invoke-CargoTest 'Phase 4: Chunkable Adapters (Class A2)' @('test', '-p', 'mesh-adapters')
}
if ($Phase -eq 0 -or $Phase -eq 5) {
    Invoke-CargoTest 'Phase 5: LLM Tier (Class B)' @('test', '-p', 'mesh-llm')
}
if ($Phase -eq 0 -or $Phase -eq 6) {
    Invoke-CargoTest 'Phase 6: Stream Tier (Class C)' @('test', '-p', 'mesh-stream')
}
if ($Phase -eq 0 -or $Phase -eq 7) {
    Invoke-CargoTest 'Phase 7: Coordinator HA (Raft & Standby)' @('test', '-p', 'mesh-ha')
}
if ($Phase -eq 0 -or $Phase -eq 8) {
    Invoke-CargoTest 'Phase 8: Experimental PV-Lite / ProjFS Skeleton' @('test', '-p', 'mesh-exec', 'pv_lite')
}
if ($Phase -eq 0 -or $Phase -eq 9) {
    Invoke-CargoTest 'Phase 9: Kernel Gate User-Mode Client' @('test', '-p', 'mesh-winplat', 'gate_client')
    & (Join-Path $PSScriptRoot 'verify-all-phases.ps1') -SkipWorkspaceTests -SkipPhase0Demo
    if ($LASTEXITCODE -ne 0) {
        throw "Phase 9 driver ABI smoke check failed with exit code $LASTEXITCODE"
    }
}

Write-Host ''
Write-Host 'PHASE DEMO(S) PASSED' -ForegroundColor Green
