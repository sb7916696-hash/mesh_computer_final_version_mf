# Installing the Mesh-Compute resident agent

`mesh-agent` is the per-machine process that represents one device to a Mesh-Compute
room. It measures the host (CPU, memory, disk, power/thermal where the platform
exposes it), registers with a coordinator, serves a loopback control API for the
`mesh` CLI and the desktop shell, and — only when its donation policy allows it —
accepts work from other devices.

It is not the scheduler, the database or the UI. Those are other processes. The
agent is deliberately one process per machine and stays useful with no coordinator
configured (standalone mode).

This document covers the packaging layer in `packaging/` (file index:
[`packaging/README.md`](../packaging/README.md)). It does not describe how to
build the whole workspace.

## Build the binary first

```sh
cargo build --release -p mesh-agent
```

The result is `target/release/mesh-agent` (`mesh-agent.exe` on Windows). The
installers do a cheap sanity check before registering anything: a PE header check
on Windows (fatal if it fails), and a `file`-based ELF/Mach-O look on Unix (a
warning, because cross-compiled and unusual builds exist). They never download or
modify the binary.

## Agent facts this guide relies on

Verified by reading `apps/mesh-agent/src/main.rs`, `config.rs` and `identity.rs` in
this tree:

| Fact | Value |
|---|---|
| Flags | `--coordinator <url>`, `--data-dir <path>`, `--name <label>`, `--control-port <u16>`, `--no-donation`, `--no-worker-loop`, `--print-config` |
| Default data dir | `~/.mesh` (`%USERPROFILE%\.mesh` on Windows); overridden by `MESH_AGENT_DATA_DIR` |
| Coordinator override | `MESH_COORDINATOR`; a bare `host:port` gets `http://` prepended |
| Control API | `127.0.0.1:9797` by default (`--control-port`, `MESH_AGENT_PORT` for the CLI) |
| Control auth | `Authorization: Bearer <control_token>` from `<data_dir>/identity.json`; `GET /v1/health` needs no auth |
| Config file | `<data_dir>/agent.json`, created on first start, read **before** flags (flags win) |

`--print-config` prints the effective JSON and exits without starting anything.
It is the fastest way to confirm precedence on a host.

## Three ways work enters the mesh

The packaging layer only starts the agent. The other two entry points live
elsewhere in the repository; they are listed here so the agent's role is clear.

1. **`mesh run -- <program> [args...]`** — the CLI posts the argv to
   `POST /v1/run` on the local agent and relays the NDJSON event stream. Useful
   flags (from `apps/mesh-cli/src/commands/run.rs`): `--name`, `--timeout-ms`,
   `--inputs`, `--outputs`, `--memory-mb`, `--cpus`, `--gpu`. The CLI finds the
   agent via `--data-dir` / `MESH_AGENT_DATA_DIR`, `--port` / `MESH_AGENT_PORT`,
   and the bearer token in `identity.json`.

   ```sh
   mesh run -- python -c "print('hello from the mesh')"
   ```

2. **Watched job directory** — the desktop shell watches an inbox and submits each
   dropped JSON descriptor, then moves the file to `done/` so nothing runs twice.
   On Windows that inbox is `%APPDATA%\com.meshcompute.app\inbox\`; the descriptor
   shape is documented in [`mesh-task-matrix.md`](mesh-task-matrix.md)
   (`name`, `workload_type`, `priority`, `timeout_ms`, `payload`). This is a
   desktop-shell feature: none of the installers here create the folder or the
   watcher, and the agent does not poll a directory by itself.

3. **Application adapters** — a job descriptor names a workload kind, and the
   executor invokes the matching adapter: `native`, `python`, `llm`, `web`,
   `render`, `train`, `spark`, `ray`, `hadoop`, `docker` (see
   [`framework-parity.md`](framework-parity.md) and
   [`mesh-task-matrix.md`](mesh-task-matrix.md)). Adapters run as child processes
   of the worker; the installers do not install or configure any of those tools.
   `docker` is documented as untested in this tree.

## Install

### Windows

Two modes, both registering the name `MeshAgent`:

```powershell
# Default: per-user logon task, runs inside the user session (toasts work).
powershell -ExecutionPolicy Bypass -File .\packaging\windows\install-agent.ps1 `
    -BinaryPath .\target\release\mesh-agent.exe `
    -Coordinator http://192.168.1.10:8080 `
    -Name studio-pc

# Headless donor: Windows service (session 0, NO toast notifications).
# Must be run from an elevated prompt; the script refuses to self-elevate.
powershell -ExecutionPolicy Bypass -File .\packaging\windows\install-agent.ps1 `
    -BinaryPath C:\Mesh\mesh-agent.exe `
    -Coordinator http://192.168.1.10:8080 -Machine
```

Options: `-ControlPort` (default 9797), `-DataDir`, `-NoDonation`, `-Machine`.

The per-user task's data dir is `%USERPROFILE%\.mesh`; `-Machine` defaults to
`%ProgramData%\Mesh\agent`. The task XML puts the executable in `<Command>` and
the flags in `<Arguments>`, so a path with spaces is not split.

Task Scheduler settings worth knowing: `LogonTrigger` + `InteractiveToken`,
`LeastPrivilege`, `ExecutionTimeLimit=PT0S` (no kill), `MultipleInstancesPolicy
IgnoreNew`, and `RestartOnFailure` `PT1M` × 999.

### Linux (systemd only)

```sh
# User unit: ~/.config/systemd/user/mesh-agent.service, data in ~/.mesh.
sh packaging/linux/install-agent.sh --coordinator http://192.168.1.10:8080

# Headless donor: /etc/systemd/system/mesh-agent.service, data in /var/lib/mesh,
# runs as the pre-existing "mesh" account. Needs root.
sudo sh packaging/linux/install-agent.sh --system --coordinator http://192.168.1.10:8080
```

Options: `--system`, `--coordinator`, `--binary`, `--name`, `--port`,
`--no-donation`, `--no-verify`, `--require-health`, `--help`.

The system unit requires a service account; the installer prints the exact
`useradd` line and exits if it is missing. It does not create the account itself.
Both units set `Restart=always`, `StartLimitIntervalSec=0`, `KillSignal=SIGINT`
(the agent waits for ctrl-c) and a 15 s stop timeout. The user unit keeps
`ReadWritePaths=%h/.mesh`, matching the `--data-dir` it writes; the system unit
relies on `StateDirectory=mesh`, matching `/var/lib/mesh`.

### macOS

```sh
sh packaging/macos/install-agent.sh --coordinator http://192.168.1.10:8080
```

Installs `~/.local/bin/mesh-agent`, `~/Library/LaunchAgents/com.mesh.agent.plist`,
logs to `~/Library/Logs/mesh-agent.log`, data in `~/.mesh`. There is no
LaunchDaemon variant: a daemon has no Aqua session, so notifications could not be
shown. `KeepAlive` is a dict with `SuccessfulExit=false`, so a crash is restarted
but an operator's clean stop is not fought. The installer removes
`com.apple.quarantine` from the installed copy when present, because launchd will
otherwise refuse to execute it.

Options: `--binary`, `--coordinator`, `--no-donation`, `--no-verify`,
`--require-health`, `--help`. There is no `--port` flag here; the plist passes
`--control-port 9797`.

### Android

Source only, never built here. See `packaging/android/README.md`; there is no
install command because there is no APK, and the module has no transport yet.

## Health check

On the machine running the agent:

```sh
curl -s http://127.0.0.1:9797/v1/health
```

Expected body (version is the built one):

```json
{"ok":true,"service":"mesh-agent","version":"0.1.0"}
```

Windows PowerShell 5.1: use `curl.exe`, because plain `curl` is an alias for
`Invoke-WebRequest`:

```powershell
curl.exe -s http://127.0.0.1:9797/v1/health
```

Every other `/v1/*` request needs the bearer token from
`<data_dir>/identity.json`; the `mesh` CLI reads it for you. The socket is bound
to loopback only, and the API additionally checks the peer address. If the port
does not answer yet, remember that the agent takes its first telemetry sample
before binding; give it a moment and read the service log rather than re-running
the installer.

## Where identity and data live

| Platform | Data directory | Created by |
|---|---|---|
| Windows, per-user | `%USERPROFILE%\.mesh` | installer (directory) |
| Windows, `-Machine` | `%ProgramData%\Mesh\agent` | installer (directory) |
| Linux, user unit | `~/.mesh` | installer, mode 700 |
| Linux, system unit | `/var/lib/mesh` | `StateDirectory=mesh`, mode 700 |
| macOS | `~/.mesh` | installer, mode 700 |

The agent writes:

- `identity.json` — `node_id` and `control_token`. The node id is what the
  coordinator recognises across restarts; the token is the loopback API secret
  (never sent to the coordinator). Treat the file as a credential. The Unix
  installers make the containing directory 700; the file itself is written with
  the agent's umask, so do not loosen the directory.
- `agent.json` — the persisted configuration (coordinator URL, display name,
  control port, `accept_remote_work`, `run_worker_loop`, admission and donation
  policy). It is read on every start and flags override it.

Task staging/scratch data is written under the same data-directory tree when work
runs (the restore path is handed a staging directory and verifies hashes before
writing outputs). Deleting the data directory is therefore not "cleanup": it
gives the node a new identity and discards staged state.

## Opting out of donation

Donation is what a device gives to other devices. To keep this device as a
controller only:

- at install time: `-NoDonation` on Windows, `--no-donation` on Linux/macOS;
- on an existing install: add `--no-donation` to the unit/plist/task arguments,
  or set `"accept_remote_work": false` in `agent.json` (flags still win over the
  file);
- `--no-worker-loop` is different: it keeps the control API but stops pulling
  remote work even if donation is enabled.

The config surface (`accept_remote_work`, `run_worker_loop`, donation policy) is
persisted in `agent.json`; use `mesh-agent --print-config --data-dir <dir>` to see
the effective values without starting the agent.

## Uninstall and rollback

Uninstalling stops the agent and removes the registration. **The binary and the
data directory are kept** unless you remove them explicitly.

Windows:

```powershell
# Per-user task
powershell -ExecutionPolicy Bypass -File .\packaging\windows\uninstall-agent.ps1

# Service (elevated)
powershell -ExecutionPolicy Bypass -File .\packaging\windows\uninstall-agent.ps1 -Machine

# Also delete identity.json and staged data. Refused without -Force.
powershell -ExecutionPolicy Bypass -File .\packaging\windows\uninstall-agent.ps1 -Purge -Force
```

Linux:

```sh
# User unit
systemctl --user disable --now mesh-agent.service
rm -f ~/.config/systemd/user/mesh-agent.service
systemctl --user daemon-reload
rm -f ~/.local/bin/mesh-agent

# System unit
sudo systemctl disable --now mesh-agent.service
sudo rm -f /etc/systemd/system/mesh-agent.service
sudo systemctl daemon-reload
sudo rm -f /usr/local/bin/mesh-agent
```

macOS:

```sh
launchctl bootout "gui/$(id -u)/com.mesh.agent"
rm -f ~/Library/LaunchAgents/com.mesh.agent.plist
rm -f ~/.local/bin/mesh-agent
```

To fully forget the node, remove the data directory as well (`~/.mesh`, or
`/var/lib/mesh` / `%ProgramData%\Mesh\agent` in the machine modes). Reinstalling
without deleting it reuses the same node id, which is usually what the coordinator
expects.

## What has and has not been verified

Verified on the Windows host that produced this packaging layer:

- `packaging/windows/install-agent.ps1` and `uninstall-agent.ps1`: parsed with
  `[System.Management.Automation.Language.Parser]::ParseFile` (PowerShell 5.1),
  **0 errors** each. They were **not executed**; no task or service was
  registered.
- `packaging/windows/mesh-agent.xml`: parsed with `[xml]`; the token render was
  simulated in memory (including a path with spaces) and re-parsed. `<Command>`
  held only the exe, `<Arguments>` held only flags, and `RestartOnFailure` was
  `PT1M`. `schtasks` was never invoked, so schema acceptance by Task Scheduler is
  unproven.
- `packaging/macos/com.mesh.agent.plist` and
  `packaging/android/app/src/main/AndroidManifest.xml`: parsed with `[xml]`. The
  plist has `Label`, `ProgramArguments`, `RunAtLoad=true` and a `KeepAlive` dict
  with `SuccessfulExit=false`. The token-render was simulated; `plutil` was not
  run because there is no macOS host here.
- `packaging/linux/install-agent.sh` and `packaging/macos/install-agent.sh`:
  `bash -n` under Git Bash 5.3.15 (Cygwin on Windows) reports no syntax errors.
  This is not the target shell and not the target OS.
- Linux unit templates: checked by text/structure (`[Unit]`, `[Service]`,
  `[Install]`, absolute `ExecStart`, `Restart=always`, `WantedBy`). A rendered
  `ExecStart` was simulated with `%`, `$`, `&` and `|` in the label and URL; no
  template token remained. `systemd-analyze verify` was not run.
- The Linux installer's argument handling was exercised for `--help` and two
  error paths (missing coordinator, non-numeric port). It stopped at validation
  each time; nothing was installed.
- The health contract (`GET /v1/health`, no auth, `{"ok":true,...}`) was read from
  `apps/mesh-agent/src/control.rs`, not probed against a running agent.

Not verified at all:

- **Linux**: no unit was installed, no service started, no `systemctl` command
  run, no ELF binary installed. `systemd-analyze`, `journalctl` and the
  `mesh` service account were not exercised.
- **macOS**: no Mac was available. `launchctl`, `plutil`, `xattr`, `install` and
  the quarantine path were never run. Gatekeeper behaviour is documented, not
  observed.
- **Android**: no SDK, NDK, Gradle wrapper or emulator exists on this host. The
  Kotlin was reviewed by reading only; nothing was compiled, installed or run.
  The API-35 boot-start restriction and `PolicyGate` thresholds are expectations,
  not measurements.
- **Windows execution**: the task XML and service registration paths were parsed
  and rendered in memory only. No toast was observed, no service started, no
  `sc.exe`/`schtasks.exe` call was made, and no elevation was attempted.
- **Any platform**: no agent was installed, started, or health-checked on real
  hardware as part of producing this documentation.
