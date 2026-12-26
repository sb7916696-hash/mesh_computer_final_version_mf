# Mesh-Compute v2 — Phase 1: Always-On Observe, Classify, Relieve

## Design Notes
- **Telemetry (`crates/mesh-winplat/src/telemetry.rs`):** Native Windows PDH (`\Processor Information(_Total)\% Processor Utility` with `% Processor Time` fallback, `% of Maximum Frequency`, `GPU Adapter Memory`, `GPU Process Memory`, `GPU Engine`), `GlobalMemoryStatusEx`, `GetPerformanceInfo`, `CreateMemoryResourceNotification`, DXGI adapter enumeration, optional dynamic NVML loading, `GetSystemPowerStatus`, `GetLastInputInfo`, and `SHQueryUserNotificationState`. Adaptive reserve: `max(user_reserve, os_baseline + 0.5 * foreground_app_working_set)`.
- **ETW Process Watcher (`crates/mesh-winplat/src/watcher.rs`):** `MeshProcWatch` session via `ferrisetw` with automatic fail-open degradation (`WatcherMode::DegradedUnelevated`) when unelevated, plus `IsProcessInJob` inspection.
- **Governor (`crates/mesh-winplat/src/governor.rs`):** Job Object IOCP memory/time notification limits, Freeze/Thaw (`NtSetInformationJobObject` / `NtSuspendProcess` / `SuspendThread` fallbacks) with dead-man auto-thaw timer, and relief ladder (priority lowering, EcoQoS, CPU rate control, working-set trim).
- **Classifier (`crates/mesh-classifier/src/lib.rs`, `pe.rs`):** First-match pipeline over user overrides, Class D exclusions, known-tool registry, PE subsystem/imports/anti-cheat static traits, dynamic traits, and learned profiles.
- **UI (`apps/desktop/frontend/src/components/OverviewView.tsx`):** Decision log and strategy coverage breakdown (`Remote`, `Chunk`, `Gateway`, `Stream`, `Relief`, `Local`, `Ignored`).

## Observed Measurements & Verification
- `cargo test -p mesh-winplat`: **18 passed, 0 failed** (including `live_windows_telemetry_plausibility`, `governor::tests::freeze_thaw_and_deadman_auto_thaw_work`, `governor::tests::job_object_iocp_and_relief_ladder_on_child`, `watcher::tests::process_tree_tracks_hierarchy_and_stops`).
- `cargo clippy -p mesh-winplat -p mesh-classifier -- -D warnings`: **0 warnings, 0 errors**.

## Known Issues / Open Items
- Full 1000-launch elevated ETW miss-rate benchmark requires running `MeshAgent` as `LocalSystem` / Administrator on a lab Windows 10/11 host.
