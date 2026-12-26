# packaging/

Install-time artifacts for the resident agent (`mesh-agent`). Nothing here builds
the binary; build it first:

```sh
cargo build --release -p mesh-agent
```

Full instructions, options, health checks, identity locations and the verified /
unverified matrix live in [`../docs/agent-install.md`](../docs/agent-install.md).
This file is only an index of what each path is for.

## Layout

| Path | Purpose | Invoked by |
|---|---|---|
| `windows/install-agent.ps1` | Registers a per-user logon task (default) or a Windows service (`-Machine`) named `MeshAgent`. Validates the PE header, copies the binary, writes the data directory, renders the task XML. | operator, PowerShell |
| `windows/uninstall-agent.ps1` | Stops and unregisters the task or service; keeps binary and data unless `-Purge -Force`. | operator, PowerShell |
| `windows/mesh-agent.xml` | Task Scheduler template. `<Command>` = executable, `<Arguments>` = flags, `RestartOnFailure` `PT1M` × 999. Substituted in memory by the installer, never written with tokens. | `install-agent.ps1` |
| `linux/install-agent.sh` | Renders and installs a systemd unit: user unit by default, `--system` for `/etc/systemd/system` + `/var/lib/mesh` + the `mesh` account. | operator, `sh`/`bash` |
| `linux/mesh-agent.service` | User-unit template (`~/.config/systemd/user`, `ReadWritePaths=%h/.mesh`). | `install-agent.sh` |
| `linux/mesh-agent-system.service` | System-unit template (`StateDirectory=mesh`, `User=mesh`). | `install-agent.sh --system` |
| `macos/install-agent.sh` | Installs `~/.local/bin/mesh-agent` and a per-user LaunchAgent, clears `com.apple.quarantine`, bootstraps the job. | operator, `sh`/`bash` |
| `macos/com.mesh.agent.plist` | LaunchAgent template: `RunAtLoad`, `KeepAlive` dict with `SuccessfulExit=false`, logs to `~/Library/Logs/mesh-agent.log`. | `install-agent.sh` |
| `android/` | Source-only Android packaging (Gradle module, manifest, `MeshAgentService`, `BootReceiver`, `PolicyGate`). No APK, no transport yet. | Android Studio, if ever built |

## Install commands

```powershell
# Windows, per-user task
powershell -ExecutionPolicy Bypass -File .\packaging\windows\install-agent.ps1 `
    -BinaryPath .\target\release\mesh-agent.exe -Coordinator http://HOST:8080

# Windows, service (elevated prompt)
powershell -ExecutionPolicy Bypass -File .\packaging\windows\install-agent.ps1 `
    -BinaryPath C:\Mesh\mesh-agent.exe -Coordinator http://HOST:8080 -Machine
```

```sh
# Linux, user unit
sh packaging/linux/install-agent.sh --coordinator http://HOST:8080

# Linux, system unit (root; requires the pre-existing "mesh" account)
sudo sh packaging/linux/install-agent.sh --system --coordinator http://HOST:8080

# macOS, LaunchAgent
sh packaging/macos/install-agent.sh --coordinator http://HOST:8080
```

Health, from the machine running the agent:

```sh
curl -s http://127.0.0.1:9797/v1/health
# {"ok":true,"service":"mesh-agent","version":"0.1.0"}
```

## Don't edit these blindly

- The Windows task XML is deliberately split into `<Command>` + `<Arguments>` so
  binary paths containing spaces survive. Do not collapse them into one string.
- The systemd templates are substituted with `sed`, so a literal `__MESH_*__`
  token anywhere in a comment or value is a hazard: the installer's leftover-token
  check aborts. Keep comments token-free.
- The macOS plist has the same constraint, and launchd will refuse a quarantined
  binary, which is why the installer runs `xattr -d com.apple.quarantine`.
- Both Unix installers pass `--control-port` explicitly. `agent.json` is read
  *before* command-line flags, so without the explicit flag a previously written
  config could silently move the documented port.

## Validation status

| Artifact | Checked here | Not checked here |
|---|---|---|
| `windows/*.ps1` | parsed, PowerShell 5.1 AST, 0 errors | execution, `schtasks`/`sc.exe`, elevation |
| `windows/mesh-agent.xml` | `[xml]` parse + simulated render with spaced path | Task Scheduler schema acceptance |
| `linux/*.sh` | `bash -n` (Git Bash 5.3.15 on Windows) | Linux shell, `systemd-analyze`, actual install |
| `linux/*.service` | section/key structure, simulated render with `% $ & \|` | `systemctl`, `journalctl`, unit start |
| `macos/*.sh` | `bash -n` (Git Bash) | macOS, `launchctl`, `xattr`, `install` |
| `macos/*.plist` | `[xml]` parse, key presence, simulated render | `plutil`, launchd load |
| `android/**` | read-only review | build, install, runtime behaviour |

No installer in this directory was executed against a live service manager on any
platform while producing these files. See the last section of
[`../docs/agent-install.md`](../docs/agent-install.md) for the exact list.
