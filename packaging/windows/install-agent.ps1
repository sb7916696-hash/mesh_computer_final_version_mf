#Requires -Version 5.1
<#
.SYNOPSIS
    Installs the Mesh-Compute resident agent (mesh-agent.exe) on Windows.

.DESCRIPTION
    Two modes:

    Default (per-user logon task)
        Registers a Task Scheduler task named "MeshAgent" that starts when the
        current user logs on, inside that user's session. This is the mode that
        supports OS toast notifications. No elevation is required.

    -Machine (Windows service)
        Registers a service named "MeshAgent" with sc.exe, set to start
        automatically. Services run in session 0 and CANNOT show toast
        notifications. Intended for headless donors. Requires an elevated
        PowerShell (the script refuses rather than self-elevating).

    The script never downloads anything, never touches the network, and does
    not modify the binary. It only validates the file, creates the data
    directory, registers the task or service, and prints what it did.

.PARAMETER BinaryPath
    Path to mesh-agent.exe. Must exist and start with a valid PE header.

.PARAMETER Coordinator
    Room coordinator URL, e.g. http://192.168.1.10:8080. A bare host:port is
    accepted and gets http:// prepended, matching the agent's own
    normalization. Omit for standalone mode: the agent then never offloads.

.PARAMETER Name
    Display name shown to other devices. Defaults to the agent's own choice
    (the computer name).

.PARAMETER ControlPort
    Loopback control port for the `mesh` CLI. Default 9797 (the CLI default).

.PARAMETER DataDir
    Directory for identity.json, journals and staging. Default:
      per-user  %USERPROFILE%\.mesh
      -Machine  %ProgramData%\Mesh\agent

.PARAMETER NoDonation
    Adds --no-donation: this device will not accept workloads from other
    devices. It still works as a controller.

.PARAMETER Machine
    Install as a Windows service instead of a per-user logon task.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\install-agent.ps1 `
        -BinaryPath .\target\release\mesh-agent.exe `
        -Coordinator http://192.168.1.10:8080 -Name studio-pc

.EXAMPLE
    # Headless donor, no notifications. Run from an elevated prompt.
    powershell -ExecutionPolicy Bypass -File .\install-agent.ps1 `
        -BinaryPath C:\Mesh\mesh-agent.exe `
        -Coordinator http://192.168.1.10:8080 -Machine -NoDonation
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true, Position = 0)]
    [string]$BinaryPath,

    [string]$Coordinator,

    [string]$Name,

    [ValidateRange(1, 65535)]
    [int]$ControlPort = 9797,

    [string]$DataDir,

    [switch]$NoDonation,

    [switch]$Machine
)

$ErrorActionPreference = 'Stop'

$TaskName = 'MeshAgent'
$ServiceName = 'MeshAgent'

function Write-Step {
    param([string]$Message)
    Write-Host "==> $Message"
}

function Test-PortableExecutable {
    <#
        Cheap structural check: DOS header 'MZ', e_lfanew pointing inside the
        file, and the 'PE\0\0' signature at that offset. This catches a shell
        script, a text file, or a truncated download without loading the whole
        binary into memory.
    #>
    param([Parameter(Mandatory = $true)][string]$Path)

    $stream = $null
    try {
        $stream = [System.IO.File]::Open(
            $Path,
            [System.IO.FileMode]::Open,
            [System.IO.FileAccess]::Read,
            [System.IO.FileShare]::ReadWrite)
        if ($stream.Length -lt 0x40) { return $false }

        $reader = New-Object System.IO.BinaryReader($stream)
        if ($reader.ReadUInt16() -ne 0x5A4D) { return $false }   # 'MZ'

        $stream.Position = 0x3C
        $peOffset = $reader.ReadInt32()
        if ($peOffset -le 0) { return $false }
        if (($peOffset + 4) -gt $stream.Length) { return $false }

        $stream.Position = $peOffset
        return ($reader.ReadUInt32() -eq 0x00004550)             # 'PE\0\0'
    }
    catch {
        return $false
    }
    finally {
        if ($null -ne $stream) { $stream.Dispose() }
    }
}

function Format-Argument {
    <#
        Quote a single command-line argument when it contains whitespace or a
        quote. Good enough for paths, URLs and display names; this is not a
        general Windows argv encoder.
    #>
    param([string]$Value)
    if ($Value -match '[\s"]') {
        return '"' + $Value.Replace('"', '\"') + '"'
    }
    return $Value
}

function ConvertTo-XmlText {
    param([string]$Value)
    return $Value.Replace('&', '&amp;').
        Replace('<', '&lt;').
        Replace('>', '&gt;').
        Replace('"', '&quot;').
        Replace("'", '&apos;')
}

function Test-IsAdministrator {
    $identity = [System.Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object System.Security.Principal.WindowsPrincipal($identity)
    return $principal.IsInRole([System.Security.Principal.WindowsBuiltInRole]::Administrator)
}

# ---------------------------------------------------------------- validation

if (-not (Test-Path -LiteralPath $BinaryPath -PathType Leaf)) {
    throw "Binary not found: $BinaryPath"
}

$resolvedBinary = (Resolve-Path -LiteralPath $BinaryPath).ProviderPath
if (-not (Test-PortableExecutable -Path $resolvedBinary)) {
    throw "Not a Windows PE executable (missing MZ/PE header): $resolvedBinary"
}

if ($Coordinator -and ($Coordinator -notmatch '^https?://')) {
    $Coordinator = 'http://' + $Coordinator.TrimEnd('/')
}

$isAdministrator = Test-IsAdministrator

if ($Machine) {
    if (-not $isAdministrator) {
        throw 'Machine mode registers a Windows service and needs an elevated PowerShell. Re-run from an elevated prompt; this script will not self-elevate.'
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
# CreateDirectory, not New-Item: New-Item treats [ and ] in -Path as wildcards,
# and an operator's data path may legitimately contain them.
[System.IO.Directory]::CreateDirectory($DataDir) | Out-Null

# ---------------------------------------------------------------- arguments

$argumentParts = @('--data-dir', (Format-Argument $DataDir))
if ($Coordinator) {
    $argumentParts += @('--coordinator', (Format-Argument $Coordinator))
}
if ($Name) {
    $argumentParts += @('--name', (Format-Argument $Name))
}
$argumentParts += @('--control-port', "$ControlPort")
if ($NoDonation) {
    $argumentParts += '--no-donation'
}
$agentArguments = $argumentParts -join ' '
$fullCommand = (Format-Argument $resolvedBinary) + ' ' + $agentArguments

# ---------------------------------------------------------------- user task

function Install-UserTask {
    param(
        [string]$Binary,
        [string]$Arguments,
        [string]$DataDir,
        [string]$TaskName
    )

    $templatePath = Join-Path $PSScriptRoot 'mesh-agent.xml'
    if (-not (Test-Path -LiteralPath $templatePath -PathType Leaf)) {
        throw "Task template not found next to this script: $templatePath"
    }

    $user = "$env:USERDOMAIN\$env:USERNAME"
    if (-not $env:USERDOMAIN) { $user = $env:USERNAME }

    $template = [System.IO.File]::ReadAllText($templatePath, [System.Text.Encoding]::UTF8)
    $rendered = $template
    $rendered = $rendered.Replace('__MESH_USER__', (ConvertTo-XmlText $user))
    $rendered = $rendered.Replace('__MESH_BINARY__', (ConvertTo-XmlText $Binary))
    $rendered = $rendered.Replace('__MESH_ARGUMENTS__', (ConvertTo-XmlText $Arguments))
    $rendered = $rendered.Replace('__MESH_DATADIR__', (ConvertTo-XmlText $DataDir))

    if ($rendered -match '__MESH_[A-Z]+__') {
        throw 'The rendered task XML still contains an unrendered __MESH_*__ token.'
    }

    # schtasks expects a Unicode XML file. Re-declare the encoding to match the
    # bytes we are about to write.
    $rendered = $rendered.Replace('encoding="UTF-8"', 'encoding="UTF-16"')

    $tempPath = Join-Path ([System.IO.Path]::GetTempPath()) ('mesh-agent-task-' + [guid]::NewGuid().ToString('N') + '.xml')
    $schtasks = Join-Path $env:SystemRoot 'System32\schtasks.exe'

    try {
        [System.IO.File]::WriteAllText($tempPath, $rendered, [System.Text.Encoding]::Unicode)

        Write-Step "Registering per-user logon task '$TaskName'"
        & $schtasks /Create /TN $TaskName /XML $tempPath /F
        if ($LASTEXITCODE -ne 0) {
            throw "schtasks /Create failed with exit code $LASTEXITCODE"
        }
    }
    finally {
        if (Test-Path -LiteralPath $tempPath) {
            Remove-Item -LiteralPath $tempPath -Force
        }
    }

    # Start it now so the operator does not have to log off. A failure here is
    # not fatal: the logon trigger will start it next session.
    & $schtasks /Run /TN $TaskName | Out-Null
    if ($LASTEXITCODE -ne 0) {
        Write-Warning "Task registered, but it could not be started now (exit $LASTEXITCODE). It will start at the next logon."
    }
}

# ---------------------------------------------------------------- service

function Install-Service {
    param(
        [string]$Binary,
        [string]$Arguments,
        [string]$DataDir,
        [string]$ServiceName
    )

    $sc = Join-Path $env:SystemRoot 'System32\sc.exe'
    $binPath = (Format-Argument $Binary) + ' ' + $Arguments

    & $sc query $ServiceName 2>&1 | Out-Null
    $exists = ($LASTEXITCODE -eq 0)

    if ($exists) {
        Write-Step "Service '$ServiceName' already exists - stopping and reconfiguring"
        & $sc stop $ServiceName 2>&1 | Out-Null      # 1062 when not running; ignore
        Start-Sleep -Seconds 2

        & $sc config $ServiceName binPath= $binPath start= auto 2>&1 | Out-Null
        if ($LASTEXITCODE -ne 0) {
            throw "sc.exe config failed with exit code $LASTEXITCODE"
        }
    }
    else {
        Write-Step "Creating service '$ServiceName' (auto-start)"
        & $sc create $ServiceName binPath= $binPath start= auto DisplayName= 'Mesh-Compute Agent' 2>&1 | Out-Null
        if ($LASTEXITCODE -ne 0) {
            throw "sc.exe create failed with exit code $LASTEXITCODE"
        }
    }

    & $sc description $ServiceName 'Mesh-Compute resident device agent (system donor). No toast notifications: services run in session 0.' 2>&1 | Out-Null
    & $sc failure $ServiceName reset= 86400 actions= restart/60000/restart/60000/restart/60000 2>&1 | Out-Null

    & $sc start $ServiceName 2>&1 | Out-Null
    if ($LASTEXITCODE -ne 0) {
        Write-Warning "Service installed but not started (exit $LASTEXITCODE). Check 'sc.exe query $ServiceName' and the application event log."
    }
}

# ---------------------------------------------------------------- go

if ($Machine) {
    Install-Service -Binary $resolvedBinary -Arguments $agentArguments -DataDir $DataDir -ServiceName $ServiceName
}
else {
    Install-UserTask -Binary $resolvedBinary -Arguments $agentArguments -DataDir $DataDir -TaskName $TaskName
}

# ---------------------------------------------------------------- summary

$modeDescription = 'per-user logon task (runs in the user session, notifications available)'
$removeCommand = 'powershell -ExecutionPolicy Bypass -File .\uninstall-agent.ps1'
if ($Machine) {
    $modeDescription = 'Windows service (session 0, NO toast notifications)'
    $removeCommand = 'powershell -ExecutionPolicy Bypass -File .\uninstall-agent.ps1 -Machine'
}

Write-Host ''
Write-Host 'Mesh-Compute agent installed.'
Write-Host "  mode        : $modeDescription"
Write-Host "  name        : $TaskName"
Write-Host "  binary      : $resolvedBinary"
Write-Host "  data dir    : $DataDir"
Write-Host "  identity    : $(Join-Path $DataDir 'identity.json') (created on first start)"
Write-Host "  arguments   : $agentArguments"
Write-Host "  command     : $fullCommand"
Write-Host "  control API : http://127.0.0.1:$ControlPort (loopback only; bearer token in identity.json)"
Write-Host "  uninstall   : $removeCommand"
Write-Host ''
Write-Host 'Health: curl.exe -s http://127.0.0.1:9797/v1/health  (no auth; other endpoints need the'
Write-Host 'bearer token from identity.json). If it does not answer yet, check Task Manager for'
Write-Host 'mesh-agent.exe and the task history before assuming the install failed.'
if ($Machine) {
    Write-Host ''
    Write-Host 'WARNING: a Windows service cannot display toast notifications. If this machine has an'
    Write-Host 'interactive user who wants the notifications, reinstall without -Machine.'
}
