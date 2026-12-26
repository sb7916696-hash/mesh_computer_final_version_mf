#Requires -Version 5.1
<#
.SYNOPSIS
    Removes the Mesh-Compute resident agent registration on Windows.

.DESCRIPTION
    Removes the per-user logon task (default) or the Windows service (-Machine).
    The data directory is kept unless -Purge is passed, and -Purge is refused
    unless -Force is also passed, so a mistyped command cannot delete an
    identity.json and the journals next to it.

    The script is safe to run when nothing is installed: it reports that and
    exits 0.

.PARAMETER Machine
    Remove the Windows service instead of the per-user logon task.

.PARAMETER Purge
    Also delete the data directory (identity.json, journals, staged files).
    Requires -Force. The exact path, file count and size are printed before
    anything is removed.

.PARAMETER Force
    Confirms a -Purge. Has no effect on its own.

.PARAMETER DataDir
    Data directory to purge when it is not the default for the selected mode.
    Defaults: %USERPROFILE%\.mesh (user), %ProgramData%\Mesh\agent (-Machine).

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\uninstall-agent.ps1

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\uninstall-agent.ps1 -Purge -Force
#>
[CmdletBinding()]
param(
    [switch]$Machine,

    [switch]$Purge,

    [switch]$Force,

    [string]$DataDir
)

$ErrorActionPreference = 'Stop'

$TaskName = 'MeshAgent'
$ServiceName = 'MeshAgent'

function Write-Step {
    param([string]$Message)
    Write-Host "==> $Message"
}

function Test-IsAdministrator {
    $identity = [System.Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object System.Security.Principal.WindowsPrincipal($identity)
    return $principal.IsInRole([System.Security.Principal.WindowsBuiltInRole]::Administrator)
}

# ---------------------------------------------------------------- guards

if ($Purge -and -not $Force) {
    throw '-Purge deletes the agent identity and journals. Re-run with -Purge -Force once you have read the path it prints.'
}

if ($Machine) {
    if (-not (Test-IsAdministrator)) {
        throw 'Machine mode removes a Windows service and needs an elevated PowerShell. Re-run from an elevated prompt; this script will not self-elevate.'
    }
    if (-not $DataDir) {
        $programData = $env:ProgramData
        if (-not $programData) { $programData = 'C:\ProgramData' }
        $DataDir = Join-Path $programData 'Mesh\agent'
    }
}
else {
    if (-not $DataDir) { $DataDir = Join-Path $env:USERPROFILE '.mesh' }
}

$DataDir = [System.IO.Path]::GetFullPath($DataDir)

# Refuse to purge something that is clearly not a mesh data directory. The
# agent writes identity.json and agent.json into it; a directory that is a
# drive root or the profile root is a typing mistake, not an install.
if ($Purge) {
    $trimmed = $DataDir.TrimEnd('\')
    $roots = @()
    foreach ($candidate in @($env:USERPROFILE, $env:ProgramData, $env:SystemRoot)) {
        if ($candidate) { $roots += $candidate.TrimEnd('\') }
    }
    $isRoot = ($trimmed -match '^[A-Za-z]:$') -or ($roots -contains $trimmed)
    if ($isRoot) {
        throw "Refusing to purge '$DataDir': that is a system or profile root, not an agent data directory."
    }
}

# ---------------------------------------------------------------- plan

$targetKind = 'per-user logon task'
if ($Machine) { $targetKind = 'Windows service' }

Write-Host "Mesh-Compute agent uninstall"
Write-Host "  target     : $targetKind '$TaskName'"
Write-Host "  data dir   : $DataDir"

if ($Purge) {
    if (Test-Path -LiteralPath $DataDir -PathType Container) {
        $items = @(Get-ChildItem -LiteralPath $DataDir -Recurse -Force -ErrorAction SilentlyContinue)
        $sum = ($items | Measure-Object -Property Length -Sum).Sum
        if ($null -eq $sum) { $sum = 0 }
        $sizeMb = [math]::Round($sum / 1MB, 2)

        Write-Host ''
        Write-Host 'About to delete (irreversible):'
        Write-Host "  path       : $DataDir"
        Write-Host "  files/dirs : $($items.Count)"
        Write-Host "  size       : $sizeMb MB"
        Write-Host '  contains   : identity.json (node id and control token), agent.json, journals, staged files'
        Write-Host ''
    }
    else {
        Write-Host "  purge      : $DataDir does not exist; nothing to delete"
    }
}
else {
    Write-Host '  purge      : no (pass -Purge -Force to delete the data directory)'
}

# ---------------------------------------------------------------- remove

$removedSomething = $false

if ($Machine) {
    $sc = Join-Path $env:SystemRoot 'System32\sc.exe'

    & $sc query $ServiceName 2>&1 | Out-Null
    if ($LASTEXITCODE -eq 0) {
        Write-Step "Stopping service '$ServiceName'"
        & $sc stop $ServiceName 2>&1 | Out-Null
        Start-Sleep -Seconds 2

        Write-Step "Deleting service '$ServiceName'"
        & $sc delete $ServiceName 2>&1 | Out-Null
        if ($LASTEXITCODE -ne 0) {
            throw "sc.exe delete failed with exit code $LASTEXITCODE. A service marked for deletion needs a reboot before it can be removed again."
        }
        $removedSomething = $true
    }
    else {
        Write-Host "Service '$ServiceName' is not installed; nothing to remove."
    }
}
else {
    $schtasks = Join-Path $env:SystemRoot 'System32\schtasks.exe'

    & $schtasks /Query /TN $TaskName 2>&1 | Out-Null
    if ($LASTEXITCODE -eq 0) {
        Write-Step "Ending task '$TaskName' if it is running"
        & $schtasks /End /TN $TaskName 2>&1 | Out-Null

        Write-Step "Deleting task '$TaskName'"
        & $schtasks /Delete /TN $TaskName /F 2>&1 | Out-Null
        if ($LASTEXITCODE -ne 0) {
            throw "schtasks /Delete failed with exit code $LASTEXITCODE"
        }
        $removedSomething = $true
    }
    else {
        Write-Host "Task '$TaskName' is not installed; nothing to remove."
    }
}

# ---------------------------------------------------------------- purge

if ($Purge) {
    if (Test-Path -LiteralPath $DataDir -PathType Container) {
        Write-Step "Deleting $DataDir"
        Remove-Item -LiteralPath $DataDir -Recurse -Force
        Write-Host "Deleted $DataDir"
    }
}
else {
    Write-Host "Kept $DataDir (identity preserved; reinstall reuses the same node id)."
}

Write-Host ''
if ($removedSomething) {
    Write-Host 'Uninstalled. The binary itself was not deleted; remove it manually if you no longer need it.'
}
else {
    Write-Host 'Nothing was registered. No changes were made.'
    if (-not $Purge) {
        Write-Host "If you expected an install, check the task name '$TaskName' or run with -Machine."
    }
}
Write-Host ''
Write-Host 'Note: a stale control token in identity.json is harmless. If you keep the data directory'
Write-Host 'and reinstall, the agent keeps its node id, which is what the coordinator expects.'
