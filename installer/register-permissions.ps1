param(
    [string]$InstallDir = "C:\Program Files\Mesh-Compute",
    [switch]$Uninstall
)

$ErrorActionPreference = "SilentlyContinue"

# Clean up any legacy or prior Mesh-Compute firewall rules so duplicates never accumulate.
$ruleNames = @(
    "Mesh-Compute Coordinator TCP 8080",
    "Mesh-Compute gRPC TCP 50051",
    "Mesh-Compute LLM RPC TCP 50052",
    "Mesh-Compute Control TCP 9797",
    "Mesh-Compute LLM API TCP 11434",
    "Mesh-Compute Discovery UDP 50000",
    "Mesh-Compute Desktop App",
    "Mesh-Compute Daemon App",
    "Mesh-Compute Agent App",
    "Mesh-Compute CLI App",
    "Mesh-Compute Launcher App",
    "Mesh-Compute llama-server",
    "Mesh-Compute llama-cli",
    "Mesh-Compute llama-completion",
    "Mesh-Compute ggml-rpc-server"
)

foreach ($name in $ruleNames) {
    & netsh.exe advfirewall firewall delete rule ("name=" + $name) | Out-Null
}

if ($Uninstall) {
    exit 0
}

# 1. Open all Coordinator / gRPC / RPC / Discovery / LLM ports (Inbound + Outbound, Any profile)
$ports = @(
    @{ Name = "Mesh-Compute Coordinator TCP 8080"; Protocol = "TCP"; Port = "8080" },
    @{ Name = "Mesh-Compute gRPC TCP 50051";       Protocol = "TCP"; Port = "50051" },
    @{ Name = "Mesh-Compute LLM RPC TCP 50052";    Protocol = "TCP"; Port = "50052" },
    @{ Name = "Mesh-Compute Control TCP 9797";     Protocol = "TCP"; Port = "9797" },
    @{ Name = "Mesh-Compute LLM API TCP 11434";    Protocol = "TCP"; Port = "11434" },
    @{ Name = "Mesh-Compute Discovery UDP 50000";  Protocol = "UDP"; Port = "50000" }
)

foreach ($p in $ports) {
    foreach ($dir in @("in", "out")) {
        & netsh.exe advfirewall firewall add rule `
            ("name=" + $p.Name) `
            ("dir=" + $dir) `
            action=allow `
            ("protocol=" + $p.Protocol) `
            ("localport=" + $p.Port) `
            profile=any `
            enable=yes | Out-Null
    }
}

# 2. Allow all Mesh-Compute executables through Windows Defender Firewall (Inbound + Outbound)
$exes = @(
    @{ Name = "Mesh-Compute Desktop App";  Path = (Join-Path $InstallDir "mesh-desktop.exe") },
    @{ Name = "Mesh-Compute Daemon App";   Path = (Join-Path $InstallDir "mesh-daemon.exe") },
    @{ Name = "Mesh-Compute Agent App";    Path = (Join-Path $InstallDir "mesh-agent.exe") },
    @{ Name = "Mesh-Compute CLI App";      Path = (Join-Path $InstallDir "mesh.exe") },
    @{ Name = "Mesh-Compute Launcher App"; Path = (Join-Path $InstallDir "mesh-launch.exe") }
)

foreach ($e in $exes) {
    if (Test-Path $e.Path) {
        foreach ($dir in @("in", "out")) {
            & netsh.exe advfirewall firewall add rule `
                ("name=" + $e.Name) `
                ("dir=" + $dir) `
                action=allow `
                ("program=" + $e.Path) `
                profile=any `
                enable=yes | Out-Null
        }
    }
}

# 3. Allow distributed llama.cpp / ggml-rpc binaries if installed under WinGet Packages
Get-ChildItem "C:\Users\*\AppData\Local\Microsoft\WinGet\Packages\ggml.llamacpp*" -Filter "*.exe" -ErrorAction SilentlyContinue |
    Where-Object { $_.Name -in @("llama-server.exe", "llama-cli.exe", "llama-completion.exe", "ggml-rpc-server.exe") } |
    Select-Object -First 8 |
    ForEach-Object {
        $rule = "Mesh-Compute " + $_.BaseName
        foreach ($dir in @("in", "out")) {
            & netsh.exe advfirewall firewall add rule `
                ("name=" + $rule) `
                ("dir=" + $dir) `
                action=allow `
                ("program=" + $_.FullName) `
                profile=any `
                enable=yes | Out-Null
        }
    }

exit 0
