# Mesh-Compute v2 — Current Repository State vs. Master Prompt Spec

Generated: 2026-12-04  
Repository: `C:\meshcomputer(final-version-mf)`

## 1. Existing Workspace Inventory

### Apps (`apps/*`)
- `apps/mesh-daemon` (`mesh-daemon`): Coordinator + optional worker daemon. Exposes REST `:8080`, gRPC `:50051` (`tonic`), UDP discovery beacon `:50000` (with `/20` directed subnet broadcast fixes), SQLite persistence (`mesh.db`), task adapters (`adapters.rs`), harness integration (`harness.rs`), LLM helper (`llm.rs`), artifact transfer (`artifacts.rs`, `transfer.rs`), and worker loop (`worker.rs`). **Currently uses plain HTTP/gRPC by default and binds coordinator role to the launching host unless externalized.**
- `apps/mesh-agent` (`mesh-agent`): Per-node loopback control agent (`127.0.0.1:9797`), local telemetry & admission (`control.rs`, `local.rs`), `offload::prepare` staging, SHA-256 artifact restore (`restore.rs`), notifications outbox (`notifications.sqlite`), and worker polling loop (`worker.rs`). **Currently evaluates only explicit submissions (`mesh run` / `/v1/run` / Desktop "Submit via Offload Engine"); lacks system-wide ETW observation, Job Object governor, Freeze-Decide-Resume, IFEO launcher, and Windows Service mode.**
- `apps/mesh-cli` (`mesh-cli`): CLI (`mesh run`, `mesh coordinator`, `mesh status`, `mesh logs`) streaming NDJSON from `127.0.0.1:9797`.
- `apps/desktop` (`mesh-desktop`): Tauri + React/TypeScript control plane (`OverviewView`, `TasksView`, `NodesView`, `SettingsView`, `NetworkGatewayView`). Includes recent `/20` UDP `:50000` + ARP discovery scan, `SINGLE` admin agent ID authorization fix, and **Run & Auto-Offload Heavy Task (Threshold Gate)** card.
- `apps/android`, `apps/android-build`: Android APK client helpers (preserved intact).

### Existing Crates (`crates/*`)
- `mesh-types`: Domain types (`NodeId`, `ClusterId`, `TaskId`, `GovernanceMode`, `NodeRole`, `TrustState`, `NodeStatus`, `ExecutionMode`, `TaskState`, `WorkloadType`, `AdmissionPolicy`, `DonationPolicy`, etc.).
- `mesh-proto`: `tonic-build` protobuf compilation (`common.proto`, `cluster.proto`, `worker.proto`).
- `mesh-core`, `mesh-config`, `mesh-ipc`, `mesh-notifications`.
- `mesh-security`: `NodeIdentity`, `PairingCode`, `PairingManager` (6-digit random code with expiry & attempts limit, plain HTTP verify endpoint — **needs PAKE pairing, Room CA `rcgen` mTLS certs, and capability tokens**).
- `mesh-discovery`: UDP `:50000` JSON `DiscoveryAnnouncement` + `DiscoveryService`/`DiscoveryListener` (**needs HMAC authentication with room key**).
- `mesh-network`: `ConnectionManager` pool tracker (**needs actual QUIC `quinn` + `rustls` mTLS transport + RTT/bandwidth probing**).
- `mesh-telemetry`: Uses `sysinfo` + `nvidia-smi` + PowerShell `Win32_VideoController` / `Win32_Battery` / `MSAcpi_ThermalZoneTemperature` subprocess polling (**needs native Windows PDH + DXGI + NVML dynamic load + `GlobalMemoryStatusEx` / `GetLastInputInfo` via `mesh-winplat` to match Task Manager within 5% without PowerShell subprocess stalls**).
- `mesh-algorithms`: Pure deterministic `Scheduler`, `EligibilityFilter`, `CompletionEstimator`, `EwmaEstimator`, `PlacementEngine`, `PriorityAgingQueue`, `HeartbeatFailureDetector` (fixed ms thresholds — **needs v2 Filter/Score/Reserve/Confirm with resource ledger, phi-accrual failure detector, weighted DRF, EASY backfill, HTCondor owner-first preemption, gang scheduling, and calibration**).
- `mesh-scheduler`, `mesh-store`, `mesh-transfer`, `mesh-platform`: Baseline helpers (**`mesh-platform` uses `taskkill` CLI; Windows internals must migrate to `mesh-winplat`**).
- `mesh-runtime-*` (`api`, `native`, `python`, `llm`, `distributed-llm`, `render`, `streaming`, `wasm`): Baseline runtime descriptors/stubs.

### Current `settings.json` Schema (Desktop & Agent)
Desktop `Settings` (`AppData\Roaming\com.meshcompute.app\settings.json`) and `AgentConfig` (`%USERPROFILE%\.mesh\agent.json`):
- Existing fields: `coordinator_url`, `agent_port`, `data_dir`, `conflict_policy`, `notification_channel`, `reserve_cpu_percent`, `reserve_memory_bytes`, `reserve_vram_bytes`, `network_role`, `display_name`, `accept_remote_work`, `allow_on_battery`, `max_concurrent_tasks`.
- **v2 Delta:** Keep all existing top-level keys intact for backward compatibility and add optional nested blocks (`auto_offload`, `reserves`, `decision`, `contribution`, `weights`, `llm`, `exclusions`, `cas`, `safety`) with safe defaults.

### Baseline Regression Items (Already Fixed in Local Repo, Add Regression Tests)
1. `/20` Wi-Fi subnet directed broadcast (`192.168.15.255:50000`) & UDP `:50000` + `Get-NetNeighbor` subnet scan.
2. `SINGLE`-mode Host Admin `mesh-agent` ID authorization (`admin_agent_node_id`).
3. Desktop UI **Submit via Offload Engine** routing through `mesh-agent` `/v1/run` with isolated temp `cwd`.

### Environment & Toolchain Check (Observed)
- Rust: `rustc 1.100.0`, `cargo 1.100.0` (`x86_64-pc-windows-msvc`).
- Windows SDK `10.0.26100.0` (`um`/`ucrt`) installed; **Windows Driver Kit (WDK `km/ntddk.h`) is NOT currently installed on this host** (recorded in `docs/v2/verify-log.md`).
- Workspace tests currently reside in `apps/*` and `crates/*` inline `#[cfg(test)]` + `apps/mesh-agent/tests/e2e_*` (root `tests/*` dirs are empty).
