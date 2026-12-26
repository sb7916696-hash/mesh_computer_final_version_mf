# Mesh-Compute

**Mesh-Compute lets the laptops around you share their power.** When your laptop is busy, the programs you start run on another laptop on the same Wi-Fi, and the output and files come back to yours. You start programs the way you always do. There is no cloud and no account.

---

## Purpose

One laptop is often overloaded while another sits idle next to it. Mesh-Compute puts the idle one to work, without copying projects across or installing the same tools twice. It is for students, developers and small teams who have more than one Windows laptop and want heavy work to finish without freezing the one they are using.

### What it can do

- **Move the programs you start** when your laptop is busy: Python, Node.js, Java, C, C++, Rust, .NET, video and audio conversion, model training on the processor, website builds, your own `.exe`, and other console programs.
- **Run them without installing them there.** The other laptop uses the program and files straight from your disk.
- **Bring back** the output, the files and the exit code.
- **Recover from trouble.** If Wi-Fi drops or the other laptop leaves, the job finishes on your laptop.
- **Work in both directions.** Any laptop in the room can send work and receive it.
- **Stream games** and split large language models between devices.

In our test, 66 of 69 kinds of task ran on the other laptop with a correct result. See [the full list](testing/RESULTS.md).

### What it can't do

- **Move a program that is already running.** Mesh decides when a program starts.
- **Join laptops into one bigger computer.** An ordinary program runs on one laptop at a time. A game is not made faster; it runs on one device and is streamed to another.
- **Make short jobs faster.** Sending a job takes a few seconds, and longer the first time a program is used.
- **Move everything.** PowerShell and Bash scripts, installers, drivers, Git and package tools stay on your laptop, and so do jobs that use a service running on it. Programs started by a script can still move.
- **Work over the internet.** The devices must be on the same Wi-Fi or hotspot, and the other laptops must join again if the one that made the room changes network.
- **Run on macOS or Linux.** Mesh supports Windows laptops, with Android phones as companions.

### Not tested yet

This is a beta. Training on a graphics card, and PHP, Ruby, Go and R, have not been tested. Game streaming, model splitting and the Android app were not retested for 1.0.0.

> **Only share a room with people you trust.** While your program runs on another laptop, that laptop can read files on yours, except known places for passwords and keys and personal folders the program does not work in. Programs from other people run under your Windows account and can open your files. See [SECURITY.md](SECURITY.md).

---

## Downloads (Releases)

Install the prebuilt packages directly from the [**Release v1.0.0 (beta)**](https://github.com/sb7916696-hash/mesh_computer_final_version_mf/releases/tag/v1.0.0):

| Platform | Package | Download | Notes |
|---|---|---|---|
| **Windows (x64)** | Windows All-in-One Installer | [**MeshComputeSetup-v1.0.0.exe**](https://github.com/sb7916696-hash/mesh_computer_final_version_mf/releases/download/v1.0.0/MeshComputeSetup-v1.0.0.exe) | Includes `mesh-desktop`, `mesh-daemon`, `mesh-agent`, CLI (`mesh`), `llama.cpp` runtime, Sunshine stream host, WebView2 bootstrapper, auto firewall/discovery setup, and bundled mobile APK. |
| **Android (7.0+)** | All-in-One Mobile App | [**MeshCompute-v1.0.0.apk**](https://github.com/sb7916696-hash/mesh_computer_final_version_mf/releases/download/v1.0.0/MeshCompute-v1.0.0.apk) | Single self-contained APK: host or join rooms, run native compute tasks persistently in the background, view live node telemetry, and stream host PC games directly inside the app. |

---

## How It Works

Mesh-Compute turns idle laptops, desktops, and mobile phones on the same Wi-Fi or hotspot into a cooperative execution mesh. Whenever a device nears its configured CPU or memory limits—or when distributed jobs or streams are requested—eligible work moves seamlessly across peers and returns outputs to the originating device.

### Supported Offload Workloads

- **Automatic Heavy Process Offloading (`mesh-agent`)**: Monitors local CPU and RAM headroom thresholds in real time, intercepts eligible heavy compute/batch workloads (Python scripts, Node batches, Cargo/Rust compiles, compute binaries) when local headroom is exceeded, dispatches them to the best peer, and returns outputs and artifacts back to the sender.
- **Distributed 3D Rendering & Media Processing**: Offloads heavy **Blender** scene renders and **FFmpeg** video transcoding/encoding tasks across higher-headroom machines on the LAN.
- **Local LLM Serving & Multi-Node Layer Splitting (`llama.cpp` + `ggml-rpc`)**: Runs an OpenAI & Ollama-compatible local gateway (`127.0.0.1:11434`) that routes or splits large `.gguf` models across GPUs and RAM on connected peers.
- **Background Cloud-Style Game Streaming**: Launches installed host games (Steam/Epic/standalone `.exe`) silently in background window mode (`PrintWindow` + targeted window input) and streams video + WASAPI audio directly into the Android app with an adaptive 16-button dual-stick PPSSPP-style overlay and per-game key customization.
- **Parallel Batch Sharding**: Splits compatible workloads into concurrent shards distributed across online desktop and Android nodes based on predicted completion time and live node capacity.

---

## Key Capabilities

| Area | Capabilities |
|---|---|
| **Zero-Config LAN & Hotspot Discovery** | Combines UDP `:50000` broadcast/beacons (`MulticastLock` on Android) with parallel `/24` active-subnet discovery and 6-digit pairing codes (`code@ip`), working across home Wi-Fi and mobile hotspots. |
| **Live Hardware Telemetry** | Reports per-node CPU utilization `%`, SoC/CPU model, thread count, architecture, RAM availability, free storage, GPU/VRAM, Wi-Fi link speed, battery state, and thermal sensors. |
| **Persistent Mobile Execution** | Uses an Android Foreground Service with `PARTIAL_WAKE_LOCK`, `WifiLock`, native 5-second heartbeats, and native compute executors (`prime_count`, `matrix_mul`, `sha256`) so phones remain online and responsive even with the screen off. |
| **Push Notifications** | Real-time desktop toasts and Android heads-up alerts notify users when tasks offload/complete or when host games become ready to stream. |
| **Per-Game Control Settings** | Automatic genre-aware mapping across 8 PC game archetypes (Third-Person Action, FPS/BR, Open World, Action RPG, Fighting, Racing/Sports, 2D/Indie, Desktop) with per-game remapping (e.g. `SEL -> M`, `START -> ESC`) saved per title. |
| **Headless Server Mode** | Windows installs include `start-mesh-server.cmd` to run the coordinator, LLM gateway, and streaming host in terminal log mode without opening the GUI window. |

---

## Quick Start

### 1. Windows Host Setup
1. Download and run [**MeshComputeSetup-v1.0.0.exe**](https://github.com/sb7916696-hash/mesh_computer_final_version_mf/releases/download/v1.0.0/MeshComputeSetup-v1.0.0.exe) as Administrator (automatically configures inbound/outbound Windows Firewall rules for TCP `8080-8099`, UDP `50000`, UDP `5353`, `50051`, `50052-50064`, `11434`, and streaming ports across Private & Public profiles).
2. Open **Mesh-Compute** (or **Mesh-Compute Server (No GUI)** from the Start Menu).
3. Choose **Host a room**, select **Multiple** (every peer can send and execute) or **Single** (admin controls offloading), and note the **6-digit join code**.
4. In **Settings → Offload thresholds**, adjust **Auto-offload above CPU load** and **Memory reserve** to control when local heavy workloads offload to peers.

### 2. Android Setup (Phone / Tablet)
1. Download and install [**MeshCompute-v1.0.0.apk**](https://github.com/sb7916696-hash/mesh_computer_final_version_mf/releases/download/v1.0.0/MeshCompute-v1.0.0.apk).
2. Grant **Notifications** and **Unrestricted Background Battery** when prompted (keeps background task execution, heartbeats, and push alerts active while locked).
3. Open **Join a room**, enter the 6-digit code shown on the host (auto-scan finds the host on your Wi-Fi or hotspot automatically), or host a room directly from your phone.
4. Open the **Stream** tab and tap **Play** on any detected game to launch the fullscreen built-in player. Use **Map** inside the player to switch control presets, customize any button's key (`SEL=M`, `START=ESC`, etc.), or switch between Background Window and Direct Focus input.

---

## Architecture & Workspace Layout

- **Core Control Plane & Scheduler**: Rust (`Tokio`, `Axum`, `Tonic` gRPC, `Quinn` QUIC, `SQLite` WAL mode)
- **Desktop Application**: Tauri 2 + React + TypeScript + Tailwind CSS
- **Android Client & Worker**: Native Android `WebView` + `ForegroundService` + `SurfaceView` MJPEG/PCM Player + embedded HTTP/UDP mobile coordinator
- **Host Media & Input Relay**: Win32 `PrintWindow` / GDI+ JPEG capture + WASAPI loopback audio + `PostMessageW` / `SendInput` relay

```text
mesh-compute/
├── apps/
│   ├── mesh-daemon/        # Coordinator API, task scheduler, LLM gateway, stream relay
│   ├── mesh-agent/         # Host telemetry, headroom guardrails, auto-offload supervisor
│   ├── mesh-cli/           # CLI tools (mesh)
│   ├── mesh-launch/        # Holds a program while its copy runs elsewhere
│   ├── desktop/            # Tauri host wrapper & React frontend
│   └── android-build/      # All-in-one Android APK project & build script
├── crates/                 # Shared Rust workspace libraries (algorithms, classifier, security, etc.)
├── config/                 # Default daemon & agent TOML configs
├── installer/              # Inno Setup script, firewall/permission helper, redist staging
├── migrations/             # SQLite database schema migrations
├── proto/                  # gRPC protobuf definitions
└── workloads/              # Example distributed task scripts
```

---

## Building from Source

### Prerequisites
- Rust toolchain (`1.80+`) & Cargo
- Node.js (`20+`) & npm
- Android SDK (`build-tools 35.0.0`, `platforms/android-36`) + JDK 17/21 (for Android APK)
- Inno Setup 6 (for Windows `.exe` packaging)

### Build Commands

```powershell
# 1. Build frontend
cd apps\desktop\frontend
npm install
npm run build

# 2. Build Android APK
powershell -ExecutionPolicy Bypass -File apps\android-build\build-apk.ps1

# 3. Build Release Rust binaries
cargo build --release -p mesh-daemon -p mesh-agent -p mesh-desktop -p mesh-cli -p mesh-launch -p mesh-guest

# 4. Package Windows Installer
powershell -ExecutionPolicy Bypass -File installer\prepare-redist.ps1
& "C:\Program Files (x86)\Inno Setup 6\ISCC.exe" installer\mesh-setup.iss
```

---

## License

Licensed under either [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE), as you choose. The installer also includes [other programs with their own licences](installer/licenses/THIRD-PARTY.txt).
