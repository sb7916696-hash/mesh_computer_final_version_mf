# Mesh-Compute Real-World 2-Laptop Test Suite

This directory contains turnkey test scripts and distributed workload payloads to test Mesh-Compute across two real Windows laptops on the same Local Area Network (LAN).

---

## Quick Start: 2-Laptop Setup

### Machine Roles
- **Laptop 1 (Host / Coordinator)**: Hosts the room coordinator on port `8080`, runs the local agent on port `9797`, and runs the Desktop GUI.
- **Laptop 2 (Worker Node / Joiner)**: Joins Laptop 1's room, donates compute/memory capacity, and executes offloaded tasks.

---

### Step 1: Laptop 1 (Host / Coordinator)

1. **Find Laptop 1's LAN IP Address**:
   Open PowerShell on Laptop 1 and run:
   ```powershell
   Get-NetIPAddress -AddressFamily IPv4 | Where-Object { $_.InterfaceAlias -notmatch "Loopback|vEthernet" -and $_.IPAddress -notmatch "^169\." } | Select-Object IPAddress, InterfaceAlias
   ```
   *Example: `192.168.1.105`*

2. **Start the Mesh-Compute Services**:
   In the repository root (`C:\meshcomputer(final-version-mf)`):
   ```powershell
   .\start-mesh.ps1
   ```
   This automatically launches:
   - `mesh-daemon.exe` (Coordinator listening on `http://0.0.0.0:8080`)
   - `mesh-agent.exe` (Local resident agent on port `9797`)
   - `mesh-desktop.exe` (Tauri Desktop App)

3. **Create the Room & Get 6-Digit Pairing Code**:
   - In the Desktop App, click **"Create Room"** (or in CLI run: `mesh create-room "Studio LAN"`).
   - The UI displays your **6-digit pairing code** (e.g. `849201`) with a 15-minute countdown.

---

### Step 2: Laptop 2 (Worker Node / Joiner)

1. **Connect to AC Power**:
   > **Important**: By default, `donation.allow_on_battery = false` to protect laptop battery life. Plug Laptop 2 into wall power so the agent can accept donated workloads.

2. **Join the Cluster**:
   **Option A: Via Desktop UI**:
   - Open `mesh-desktop.exe` on Laptop 2.
   - Click **"Join Room"**.
   - Enter Laptop 1's IP and port: `192.168.1.105:8080` (replace with Laptop 1's actual IP).
   - Enter the **6-digit pairing code** from Laptop 1.
   - Click **Join Room**.

   **Option B: Via Command Line (Direct Agent)**:
   ```powershell
   .\target\debug\mesh-agent.exe --coordinator http://192.168.1.105:8080 --name "Laptop2" --control-port 9797
   ```

---

### Step 3: Verify the Cluster in Desktop UI

On Laptop 1:
- Look at the Desktop App's **Overview View** or **Nodes View**.
- You will see **2 of 2 devices online**:
  - `LocalPC` (Host / Admin)
  - `Laptop2` (Worker / Donor)
- Live CPU and RAM telemetry meters will update in real time every 5 seconds.

---

## Test Suite Scripts

| Script | Purpose | Expected Behavior |
|---|---|---|
| `test-toast-notification.ps1` | Native Windows Action Center Toast verification | Fires an authentic WinRT toast notification via `ToastNotificationManager` and `Microsoft.Windows.Shell.Run`. |
| `test-memory-offload.ps1` | Memory-intensive workload offloading | Submits a task demanding 6 GB RAM. When Laptop 1's headroom is lower, admission gate triggers `offload` (constraint: `memory`), executes on Laptop 2, restores `memory_results.json`, and shows completion toast. |
| `test-cpu-offload.ps1` | Multi-threaded CPU workload offloading | Submits a compute task requiring 16 cores. Offloads to Laptop 2 when local CPU headroom is exceeded, restores `cpu_results.json`, and shows completion toast. |
| `test-split-workload.ps1` | Workload splitting / distributed batch chunking | Partitions a 10-chunk batch between Laptop 1 and Laptop 2 based on capacity, restores chunk artifacts, compiles `batch_summary.json`, and triggers completion toast. |

---

## Execution Commands

Open PowerShell in `C:\meshcomputer(final-version-mf)\workloads`:

```powershell
# 1. Test native desktop notification
.\test-toast-notification.ps1

# 2. Test memory-intensive offload
.\test-memory-offload.ps1 -MemoryMB 6144

# 3. Test CPU-intensive offload
.\test-cpu-offload.ps1 -Cores 16

# 4. Test distributed batch chunking
.\test-split-workload.ps1 -TotalChunks 10
```

*Note: The test scripts automatically prefer Python (`memory_task.py`, `cpu_task.py`, `chunk_task.py`) if Python 3 is installed, and seamlessly fall back to native PowerShell (`memory_task.ps1`, etc.) if Python is not present on the node.*

---

## Architecture & Offload Logic Audit

### 1. Fail-Fast "OR" Logic
In `apps/mesh-agent/src/control.rs` and `mesh-algorithms`:
```rust
if requirements.vram_bytes > best_vram_headroom { return AdmissionDecision::offload("vram", ...); }
if requirements.memory_bytes > memory_headroom   { return AdmissionDecision::offload("memory", ...); }
if requirements.cpu_millis > cpu_headroom       { return AdmissionDecision::offload("cpu", ...); }
if thermal.throttled                            { return AdmissionDecision::offload("thermal", ...); }
```
**Why "OR" is correct:**
System resources are strictly non-fungible:
- If a task needs 6 GB RAM, having 100% idle CPU cannot prevent an Out-Of-Memory (OOM) crash or pagefile thrashing that locks the host.
- If CPU is saturated, having 32 GB of free RAM cannot prevent interactive desktop lag.
- Therefore: `CanRunLocal = (FitsRAM AND FitsCPU AND FitsVRAM AND FitsThermal AND FitsPower)`.
- The contrapositive (offload decision) is the logical OR: `Offload = (NeedsRAM OR NeedsCPU OR NeedsVRAM OR Throttled OR LowBattery)`.

### 2. Admission Policy Gate vs Interception
- Mesh-Compute is an **explicit admission policy gate**. Tasks are submitted via `mesh run`, CLI commands, or agent REST endpoints (`POST /v1/run`).
- It does **not** perform kernel DLL injection or process hooking into external closed-source games or arbitrary desktop applications (which would violate OS sandboxes, trip anti-cheat systems, and cause blue screens).

### 3. RAM Reserve Tuning for 16 GB Machines
- Default `reserve_memory_bytes` is **2 GiB** (`2147483648` bytes).
- On a 16 GB laptop running Windows, OS and background apps typically consume 7–10 GB, leaving 6–9 GB free.
- If a user configures a 10 GB reserve floor in Settings on a 16 GB machine:
  $$\text{Available RAM (8 GB)} < \text{Reserve (10 GB)} \implies \text{Headroom} = 0\text{ MiB}$$
- At 0 MiB headroom, **every** workload offloads immediately to Laptop 2.
- For balanced 2-laptop operation on 16 GB machines, keep the reserve slider at **2.0–3.0 GiB**, leaving 5–7 GiB of working headroom for local tasks before offload triggers.
