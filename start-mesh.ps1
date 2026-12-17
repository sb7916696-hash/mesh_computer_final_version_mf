# Mesh-Compute All-in-One Launcher
# Starts Coordinator (mesh-daemon), Resident Agent (mesh-agent), and Desktop GUI (mesh-desktop)

Write-Host "Initializing Mesh-Compute..." -ForegroundColor Cyan

$WorkspaceRoot = $PSScriptRoot
if (-not $WorkspaceRoot) {
    $WorkspaceRoot = (Get-Location).Path
}
Set-Location $WorkspaceRoot

$binDir = if (Test-Path "$WorkspaceRoot\mesh-daemon.exe") {
    $WorkspaceRoot
} elseif (Test-Path "$WorkspaceRoot\target\release\mesh-daemon.exe") {
    "$WorkspaceRoot\target\release"
} else {
    "$WorkspaceRoot\target\debug"
}

function Test-PortOpen ($port) {
    try {
        $tcp = New-Object System.Net.Sockets.TcpClient
        $iar = $tcp.BeginConnect("127.0.0.1", $port, $null, $null)
        $wh = $iar.AsyncWaitHandle
        if ($wh.WaitOne(300, $false)) {
            $tcp.EndConnect($iar)
            $tcp.Close()
            return $true
        }
        $tcp.Close()
        return $false
    } catch {
        return $false
    }
}

# 1. Start mesh-daemon (Coordinator) silently if not already running on port 8080
$daemonProcess = Get-Process -Name "mesh-daemon" -ErrorAction SilentlyContinue
$daemonPortBusy = Test-PortOpen 8080

if (-not $daemonProcess -and -not $daemonPortBusy) {
    Write-Host "Launching Coordinator in background on port 8080..." -ForegroundColor Green
    Start-Process -FilePath "$binDir\mesh-daemon.exe" `
        -ArgumentList @("--coordinator", "--port", "8080", "--no-local-worker") `
        -WorkingDirectory $WorkspaceRoot `
        -WindowStyle Hidden
} else {
    Write-Host "Coordinator (mesh-daemon / port 8080) is already running." -ForegroundColor Yellow
}

Start-Sleep -Milliseconds 600

# 2. Start mesh-agent (Resident Device Agent) silently if not already running on port 9797
$agentProcess = Get-Process -Name "mesh-agent" -ErrorAction SilentlyContinue
$agentPortBusy = Test-PortOpen 9797

if (-not $agentProcess -and -not $agentPortBusy) {
    Write-Host "Launching Local Resident Agent in background on port 9797..." -ForegroundColor Green
    Start-Process -FilePath "$binDir\mesh-agent.exe" `
        -ArgumentList @("--coordinator", "http://127.0.0.1:8080", "--name", "LocalPC", "--control-port", "9797") `
        -WorkingDirectory $WorkspaceRoot `
        -WindowStyle Hidden
} else {
    Write-Host "Resident Agent (mesh-agent / port 9797) is already running." -ForegroundColor Yellow
}

Start-Sleep -Milliseconds 600

# 3. Launch Desktop UI (Tauri window)
Write-Host "Opening Mesh-Compute Desktop Console..." -ForegroundColor Cyan
Start-Process -FilePath "$binDir\mesh-desktop.exe" -WorkingDirectory $WorkspaceRoot

Write-Host "`nMesh-Compute is running!" -ForegroundColor Green
Write-Host "Coordinator: http://127.0.0.1:8080"
Write-Host "Agent API:   http://127.0.0.1:9797`n"
