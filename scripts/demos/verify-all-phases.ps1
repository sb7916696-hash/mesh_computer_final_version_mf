<#
.SYNOPSIS
    End-to-end verification script across Mesh-Compute v2 Phases 0-9.

.DESCRIPTION
    Executes:
      1. Workspace Cargo test suite (`--workspace --exclude mesh-desktop` + `mesh-desktop --lib`).
      2. Kernel pre-launch gate driver artifact & user-mode ABI smoke test (`drivers/mesh-gate/abi_smoke_test.c`)
         compiled with MSVC (`cl.exe` / Visual Studio Build Tools) and executed.
      3. Phase 0 live control-plane & CLI demo (`scripts/demos/phase0-verify.ps1`).

.PARAMETER SkipWorkspaceTests
    Skip running `cargo test --workspace`.

.PARAMETER SkipBuild
    Pass `-SkipBuild` to `phase0-verify.ps1`.

.PARAMETER SkipPhase0Demo
    Skip launching the live `mesh-agent` verification in `phase0-verify.ps1`.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\scripts\demos\verify-all-phases.ps1
#>
[CmdletBinding()]
param(
    [switch] $SkipWorkspaceTests,
    [switch] $SkipBuild,
    [switch] $SkipPhase0Demo
)

Set-StrictMode -Version 2.0
$ErrorActionPreference = 'Stop'

$RepoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)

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
Write-Host '=== Mesh-Compute v2 :: All-Phases Verification (Phases 0-9) ===' -ForegroundColor Cyan
Write-Host "Repo: $RepoRoot" -ForegroundColor DarkGray

# ---------------------------------------------------------------------------
# 1. Workspace Rust tests (v2 crates + apps + mesh-desktop --lib)
# ---------------------------------------------------------------------------
if (-not $SkipWorkspaceTests) {
    Write-Host '[1/3] Running workspace Rust tests (--workspace --exclude mesh-desktop)...' -ForegroundColor Yellow
    Push-Location $RepoRoot
    try {
        & cargo test --workspace --exclude mesh-desktop
        if ($LASTEXITCODE -ne 0) {
            throw "cargo test --workspace --exclude mesh-desktop failed with exit code $LASTEXITCODE"
        }

        Write-Host '[1b/3] Running mesh-desktop unit tests (--lib -p mesh-desktop)...' -ForegroundColor Yellow
        & cargo test --lib -p mesh-desktop
        if ($LASTEXITCODE -ne 0) {
            throw "cargo test --lib -p mesh-desktop failed with exit code $LASTEXITCODE"
        }
    } finally {
        Pop-Location
    }
    Write-Host '      Workspace tests PASSED' -ForegroundColor Green
} else {
    Write-Host '[1/3] Skipping workspace tests (-SkipWorkspaceTests)...' -ForegroundColor DarkGray
}

# ---------------------------------------------------------------------------
# 2. Check drivers/mesh-gate artifacts & run abi_smoke_test.c
# ---------------------------------------------------------------------------
Write-Host '[2/3] Checking drivers/mesh-gate & running abi_smoke_test.c...' -ForegroundColor Yellow
$DriverDir = Join-Path $RepoRoot 'drivers\mesh-gate'
$RequiredDriverFiles = @(
    'mesh-gate.h',
    'mesh-gate.c',
    'mesh-gate.inf',
    'mesh-gate.vcxproj',
    'BUILD_AND_SIGN.md',
    'abi_smoke_test.c'
)
foreach ($f in $RequiredDriverFiles) {
    $full = Join-Path $DriverDir $f
    Assert-True (Test-Path $full) "Missing driver file: $full"
}

$SmokeSrc = Join-Path $DriverDir 'abi_smoke_test.c'
$TempObj = Join-Path $env:TEMP ("mesh-gate-abi-" + [guid]::NewGuid().ToString('N') + '.obj')
$TempExe = Join-Path $env:TEMP ("mesh-gate-abi-" + [guid]::NewGuid().ToString('N') + '.exe')

try {
    $clCmd = Get-Command cl.exe -ErrorAction SilentlyContinue
    if ($clCmd) {
        & cl.exe /nologo /W4 /WX /I "$DriverDir" "/Fo:$TempObj" "$SmokeSrc" "/Fe:$TempExe"
        if ($LASTEXITCODE -ne 0) {
            throw "cl.exe failed compiling abi_smoke_test.c (exit $LASTEXITCODE)"
        }
    } else {
        $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
        Assert-True (Test-Path $vswhere) "cl.exe not on PATH and vswhere.exe not found at $vswhere"
        $vsPath = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
        Assert-True (-not [string]::IsNullOrWhiteSpace($vsPath)) 'Visual Studio C++ Build Tools installation not found'
        $vcvars = Join-Path $vsPath 'VC\Auxiliary\Build\vcvars64.bat'
        Assert-True (Test-Path $vcvars) "Missing $vcvars"

        $buildCmd = "call `"$vcvars`" >nul 2>&1 && cl /nologo /W4 /WX /I `"$DriverDir`" /Fo:`"$TempObj`" `"$SmokeSrc`" /Fe:`"$TempExe`""
        & cmd.exe /c $buildCmd
        if ($LASTEXITCODE -ne 0) {
            throw "MSVC compile of abi_smoke_test.c failed with exit code $LASTEXITCODE"
        }
    }

    $SmokeOutput = & $TempExe
    if ($LASTEXITCODE -ne 0) {
        throw "abi_smoke_test.exe failed with exit code $LASTEXITCODE"
    }
    Write-Host "      $SmokeOutput" -ForegroundColor Green
} finally {
    if (Test-Path $TempObj) { Remove-Item -Path $TempObj -Force -ErrorAction SilentlyContinue }
    if (Test-Path $TempExe) { Remove-Item -Path $TempExe -Force -ErrorAction SilentlyContinue }
}

# Report WDK kernel header presence (informational; does not fail user-mode verification)
$WdkHeaders = @(Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\Include" -Filter 'ntddk.h' -Recurse -ErrorAction SilentlyContinue)
if ($WdkHeaders.Count -gt 0) {
    Write-Host "      WDK km/ntddk.h detected: $($WdkHeaders[0].FullName)" -ForegroundColor Green
} else {
    Write-Host '      Note: WDK km/ntddk.h not installed on this host (user-mode ABI + Rust GateClient verified; .sys build requires WDK/EWDK).' -ForegroundColor DarkYellow
}

# ---------------------------------------------------------------------------
# 3. Run Phase 0 live agent + CLI verification demo
# ---------------------------------------------------------------------------
if (-not $SkipPhase0Demo) {
    Write-Host '[3/3] Running scripts/demos/phase0-verify.ps1...' -ForegroundColor Yellow
    $Phase0Script = Join-Path $PSScriptRoot 'phase0-verify.ps1'
    Assert-True (Test-Path $Phase0Script) "Missing $Phase0Script"

    if ($SkipBuild) {
        & $Phase0Script -SkipBuild
    } else {
        & $Phase0Script
    }
    if ($LASTEXITCODE -ne 0) {
        throw "phase0-verify.ps1 failed with exit code $LASTEXITCODE"
    }
} else {
    Write-Host '[3/3] Skipping phase0-verify.ps1 (-SkipPhase0Demo)...' -ForegroundColor DarkGray
}

Write-Host ''
Write-Host 'ALL PHASES VERIFICATION PASSED' -ForegroundColor Green
Write-Host ''
