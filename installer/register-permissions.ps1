param(
    [string]$InstallDir = "C:\Program Files\Mesh-Compute",
    [switch]$Uninstall,
    # Windows asks an administrator about every program that opens a port. off:
    # it stops asking, and still blocks them. on: as it was. keep: no change.
    [ValidateSet("keep", "off", "on")][string]$Questions = "keep"
)

$ErrorActionPreference = "SilentlyContinue"

# Every firewall rule this installer creates is named "Mesh-Compute ...". Removal
# is by that prefix (or by the exact list below on systems without the NetSecurity
# module), so a rule an admin created by hand is never touched, and a rule left by
# an older build is always cleaned up.
$RulePrefix = "Mesh-Compute"

$KnownRuleNames = @(
    "Mesh-Compute Coordinator TCP 8080",
    "Mesh-Compute Coordinator TCP 8080-8099",
    "Mesh-Compute gRPC TCP 50051",
    "Mesh-Compute Control TCP 9797",
    "Mesh-Compute LLM API TCP 11434",
    "Mesh-Compute RPC TCP 50052-50064",
    "Mesh-Compute Discovery UDP 50000",
    "Mesh-Compute mDNS UDP 5353",
    "Mesh-Compute Stream TCP 47984",
    "Mesh-Compute Stream TCP 47989",
    "Mesh-Compute Stream TCP 47990",
    "Mesh-Compute Stream TCP 48010",
    "Mesh-Compute Stream UDP 47998",
    "Mesh-Compute Stream UDP 47999",
    "Mesh-Compute Stream UDP 48000",
    "Mesh-Compute Stream UDP 48002",
    "Mesh-Compute Stream UDP 48010",
    "Mesh-Compute Sunshine App",
    "Mesh-Compute Desktop App",
    "Mesh-Compute Daemon App",
    "Mesh-Compute Agent App",
    "Mesh-Compute CLI App",
    "Mesh-Compute Launcher App",
    "Mesh-Compute llama-server",
    "Mesh-Compute llama-cli",
    "Mesh-Compute llama-completion",
    "Mesh-Compute ggml-rpc-server",
    "Mesh-Compute Hosted Sites"
)

function Remove-MeshRules {
    # Preferred: the NetSecurity module matches on display name exactly and is not
    # affected by display language. Present on Windows 8+.
    if (Get-Command Get-NetFirewallRule -ErrorAction SilentlyContinue) {
        Get-NetFirewallRule -ErrorAction SilentlyContinue |
            Where-Object { $_.DisplayName -like "$RulePrefix*" } |
            Remove-NetFirewallRule -ErrorAction SilentlyContinue
        return
    }
    # Fallback for Windows 7, which has no NetSecurity module: delete only the
    # exact names this installer owns.
    foreach ($name in $KnownRuleNames) {
        & netsh.exe advfirewall firewall delete rule ("name=" + $name) | Out-Null
    }
}

# Only the networks this script changed are ever put back.
function Set-Questions([string]$Choice, [string]$Folder) {
    $note = Join-Path $Folder "config\firewall-questions.txt"
    if ($Choice -eq "off" -and -not (Test-Path -LiteralPath $note)) {
        $asking = @(Get-NetFirewallProfile | Where-Object { $_.NotifyOnListen -ne "False" } | ForEach-Object { $_.Name })
        if ($asking.Count) {
            Set-Content -LiteralPath $note -Value $asking
            Set-NetFirewallProfile -Name $asking -NotifyOnListen False
        }
    }
    if ($Choice -eq "on" -and (Test-Path -LiteralPath $note)) {
        $changed = @(Get-Content -LiteralPath $note | Where-Object { $_ -in @("Domain", "Private", "Public") })
        if ($changed.Count) { Set-NetFirewallProfile -Name $changed -NotifyOnListen True }
        Remove-Item -LiteralPath $note
    }
}

# Always remove first: this makes upgrades replace stale port/program definitions
# instead of layering duplicates on top.
Remove-MeshRules

if ($Uninstall) {
    # Firewall rules are gone above. IFEO entries are removed by the installer's
    # uninstaller, which deletes only subkeys carrying the MeshManaged=1 marker.
    Set-Questions "on" $InstallDir
    exit 0
}

# Ports below are the ones the daemon/agent actually bind:
#   8080  coordinator REST + harness        config/default.toml [harness] port
#   50051 coordinator gRPC                  config/default.toml network.control_tcp_port
#   50000 discovery beacon (UDP)            config/default.toml network.discovery_udp_port
#   9797  agent control (loopback only)     config::DEFAULT_CONTROL_PORT
#   11434 local LLM endpoint (llama-server / Ollama)
#   50052-50064 llama.cpp RPC device (ggml-rpc-server), which is what receives
#               model layers during a layer split. The range matches
#               RPC_PORT_ATTEMPTS in rpc_device.rs: a daemon takes the first free
#               port from 50052, and two daemons on one machine need both.
Set-Questions $Questions $InstallDir

$ports = @(
    @{ Name = "Mesh-Compute Coordinator TCP 8080-8099"; Protocol = "TCP"; Port = "8080-8099"; Edge = "yes" },
    @{ Name = "Mesh-Compute gRPC TCP 50051";             Protocol = "TCP"; Port = "50051";     Edge = "no" },
    @{ Name = "Mesh-Compute Control TCP 9797";           Protocol = "TCP"; Port = "9797";      Edge = "no" },
    @{ Name = "Mesh-Compute LLM API TCP 11434";          Protocol = "TCP"; Port = "11434";     Edge = "no" },
    @{ Name = "Mesh-Compute Discovery UDP 50000";        Protocol = "UDP"; Port = "50000";     Edge = "yes" },
    @{ Name = "Mesh-Compute mDNS UDP 5353";              Protocol = "UDP"; Port = "5353";      Edge = "yes" },
    # Without this a peer can discover the room and still never place a layer on
    # it: the rpc device listens, the inbound connection is dropped, and the
    # split fails after loading the whole model.
    @{ Name = "Mesh-Compute RPC TCP 50052-50064";        Protocol = "TCP"; Port = "50052-50064"; Edge = "no" }
    # "Stream with mesh": players on other devices reach Sunshine and the built-in relay.
    @{ Name = "Mesh-Compute Stream TCP 47984";     Protocol = "TCP"; Port = "47984"; Edge = "yes" },
    @{ Name = "Mesh-Compute Stream TCP 47989";     Protocol = "TCP"; Port = "47989"; Edge = "yes" },
    @{ Name = "Mesh-Compute Stream TCP 47990";     Protocol = "TCP"; Port = "47990"; Edge = "yes" },
    @{ Name = "Mesh-Compute Stream TCP 48010";     Protocol = "TCP"; Port = "48010"; Edge = "yes" },
    @{ Name = "Mesh-Compute Stream UDP 47998";     Protocol = "UDP"; Port = "47998"; Edge = "yes" },
    @{ Name = "Mesh-Compute Stream UDP 47999";     Protocol = "UDP"; Port = "47999"; Edge = "yes" },
    @{ Name = "Mesh-Compute Stream UDP 48000";     Protocol = "UDP"; Port = "48000"; Edge = "yes" },
    @{ Name = "Mesh-Compute Stream UDP 48002";     Protocol = "UDP"; Port = "48002"; Edge = "yes" },
    @{ Name = "Mesh-Compute Stream UDP 48010";     Protocol = "UDP"; Port = "48010"; Edge = "yes" }
)

# Sunshine itself, wherever it is installed (per-machine or per-user). A program
# rule keeps working if the user moves Sunshine's ports in its Web UI.
$sunshineCandidates = @(
    (Join-Path $InstallDir "sunshine\sunshine.exe"),
    "C:\Program Files\Sunshine\sunshine.exe",
    "C:\Program Files (x86)\Sunshine\sunshine.exe",
    (Join-Path $env:LOCALAPPDATA "Sunshine\sunshine.exe")
)
foreach ($sx in $sunshineCandidates) {
    if (Test-Path -LiteralPath $sx) {
        $rule = "Mesh-Compute Sunshine App"
        & netsh.exe advfirewall firewall delete rule ("name=" + $rule) | Out-Null
        foreach ($dir in @("in", "out")) {
            & netsh.exe advfirewall firewall add rule `
                ("name=" + $rule) `
                ("dir=" + $dir) `
                action=allow `
                ("program=" + $sx) `
                profile=any `
                enable=yes | Out-Null
        }
    }
}

foreach ($p in $ports) {
    & netsh.exe advfirewall firewall delete rule ("name=" + $p.Name) | Out-Null
    foreach ($dir in @("in", "out")) {
        $argsList = @(
            "advfirewall", "firewall", "add", "rule",
            ("name=" + $p.Name),
            ("dir=" + $dir),
            "action=allow",
            ("protocol=" + $p.Protocol),
            ("localport=" + $p.Port),
            "profile=any",
            "enable=yes"
        )
        if ($dir -eq "in" -and $p.Edge -eq "yes") {
            $argsList += "edge=yes"
        }
        & netsh.exe @argsList | Out-Null
    }
}

# Websites and APIs run for another laptop. Private networks only.
& netsh.exe advfirewall firewall add rule "name=Mesh-Compute Hosted Sites" dir=in action=allow protocol=TCP localport=8000-8999 profile=private,domain enable=yes | Out-Null

# Allow the Mesh-Compute executables themselves (in + out) so they do not need a
# rule per ephemeral port they open.
$exes = @(
    @{ Name = "Mesh-Compute Desktop App";  Path = (Join-Path $InstallDir "mesh-desktop.exe") },
    @{ Name = "Mesh-Compute Daemon App";   Path = (Join-Path $InstallDir "mesh-daemon.exe") },
    @{ Name = "Mesh-Compute Agent App";    Path = (Join-Path $InstallDir "mesh-agent.exe") },
    @{ Name = "Mesh-Compute CLI App";      Path = (Join-Path $InstallDir "mesh.exe") },
    @{ Name = "Mesh-Compute Launcher App"; Path = (Join-Path $InstallDir "mesh-launch.exe") }
)

foreach ($e in $exes) {
    if (Test-Path $e.Path) {
        & netsh.exe advfirewall firewall delete rule ("name=" + $e.Name) | Out-Null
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

# Allow distributed llama.cpp / ggml-rpc binaries, since a worker may spawn them
# to serve a .gguf model over the LAN or to export a device for a layer split.
# Search the WinGet package, the install directory and the usual hand-unpacked
# folder: a llama.cpp copied to C:\llama.cpp is just as real as a packaged one,
# and a missing program rule for it is a silent split failure.
$llamaCandidates = @(
    (Join-Path $env:LOCALAPPDATA "Microsoft\WinGet\Packages\ggml.llamacpp*\*\*.exe"),
    (Join-Path $InstallDir "llama.cpp\*.exe"),
    (Join-Path $InstallDir "llama\*.exe"),
    "C:\llama.cpp\*.exe"
)
$llamaExes = @()
foreach ($pattern in $llamaCandidates) {
    $llamaExes += @(Get-ChildItem $pattern -ErrorAction SilentlyContinue)
}
$llamaExes |
    Where-Object { $_.Name -in @("llama-server.exe", "llama-cli.exe", "llama-completion.exe", "ggml-rpc-server.exe") } |
    Sort-Object FullName -Unique |
    Select-Object -First 12 |
    ForEach-Object {
        $rule = "Mesh-Compute " + $_.BaseName
        & netsh.exe advfirewall firewall delete rule ("name=" + $rule) | Out-Null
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
