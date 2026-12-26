# Mesh-Compute v2 — Verification Log (`VERIFY` Items)

Every item marked **VERIFY** in `MASTER_PROMPT_mesh_compute_v2.md` is tracked here as it is tested on real Windows 10/11 hardware.

| ID | Spec Section | Item to Verify | Status | Observation / Result |
|---|---|---|---|---|
| V1 | §6.11 | Maintained Rust driver framework vs WDK C (`ntddk.h`) | Checked (Host) | Windows SDK `10.0.26100.0` is present (`um`/`ucrt`), WDK kernel headers (`km/ntddk.h`) are absent on this dev machine. Decision: authored `drivers/mesh-gate` in standard WDK C + INF + shared IOCTL header (`mesh-gate.h`) so it compiles under WDK/HLK in CI/WDK shell; `abi_smoke_test.c` compiled with MSVC `/W4 /WX` and passed (`QUERY=2640, CACHE_ENTRY=32, REPLY=32`), and Rust `mesh_winplat::gate_client` tests passed. |
| V2 | §6.3 | PDH GPU & CPU counters + `GlobalMemoryStatusEx` vs Task Manager (<5%) | Verified (Smoke) | Implemented via `windows` crate Pdh/Dxgi/Win32 bindings in `crates/mesh-winplat/src/telemetry.rs`; `live_windows_telemetry_plausibility`, `adaptive_reserve_formula_matches_spec`, `pdh_instance_token_parsers`, and `nvml_absent_or_present_does_not_panic` all pass on Windows 11. |
| V3 | §6.2 | Ollama CLI endpoint env var (`OLLAMA_HOST`) | Pending Live Ollama | `mesh-llm::gateway` implements Ollama + OpenAI-compatible SSE proxy; live `ollama` CLI env var redirect pending multi-node lab run. |
| V4 | §6.4 | ETW session crates (`ferrisetw` vs `windows` raw `StartTraceW`) | Verified | `ferrisetw = "1.2.0"` builds cleanly on `rustc 1.100.0` (`x86_64-pc-windows-msvc`); `watcher::tests::{process_tree_tracks_hierarchy_and_stops, start_or_degrade_never_panics_when_unelevated, query_self_in_job_does_not_panic}` pass. |
| V5 | §6.6 | Job object freeze via `NtSetInformationJobObject` vs `NtSuspendProcess` fallback | Verified | Both paths implemented in `crates/mesh-winplat/src/governor.rs` with `SuspendThread` fallback and dead-man timer; `governor::tests::{freeze_thaw_and_deadman_auto_thaw_work, job_object_iocp_and_relief_ladder_on_child}` pass. |
| V6 | §6.10 | Game manifest locations (Steam `libraryfolders.vdf`, Epic `.item`, GOG Galaxy) | Verified | Implemented in `crates/mesh-winplat/src/inventory.rs`; `inventory::tests::{parse_steam_vdf_acf_and_epic_item, parse_synthetic_lnk_and_scan_start_menu, live_host_discovery_smoke}` pass. |
| V7 | §6.3 | `SHQueryUserNotificationState` fullscreen/presentation detection | Verified | Bound via `windows::Win32::UI::Shell::SHQueryUserNotificationState` in `crates/mesh-winplat/src/telemetry.rs` and exercised in `live_windows_telemetry_plausibility`. |
