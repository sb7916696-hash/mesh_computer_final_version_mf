# Mesh-Compute v2 — Phase 2: Remote Execution v1 (Class A1) & Zero-Config Gate

## Design Notes
- **Content-Addressed Store (`crates/mesh-cas`):** BLAKE3 chunking and storage (`store.rs`), FastCDC chunker for >64 MiB files (`chunker.rs`, 256 KiB–4 MiB), Merkle input/output trees (`merkle.rs`), and QUIC peer-to-peer transfer (`transfer.rs`).
- **Resource Profiling (`crates/mesh-profile`):** Profile keys, t-digest quantiles (P50/P95) with `P95 * 1.15` admission (`store.rs`), progress extractors (`progress.rs`), and online node speed calibration (`calibration.rs`).
- **Worker Executor & PV-Lite (`crates/mesh-exec`):** Sandboxed execution (`sandbox.rs`: restricted token, Job Object enforced limits, alternate desktop, per-task ACL directory jail, Windows Firewall outbound rules), PV-Lite manifest staging and path mapping (`pv_lite.rs`), and `executor.rs` fencing-token commit flow.
- **IFEO Accelerator (`apps/mesh-launch`, `crates/mesh-winplat/src/ifeo.rs`):** `mesh-launch.exe` proxy with 150 ms agent-pipe timeout fail-open, `DEBUG_ONLY_THIS_PROCESS` IFEO bypass for local runs, stdio/Ctrl-C forwarding, and `MeshManaged=1` registry reconciliation on startup/leave/panic.
- **App Inventory (`crates/mesh-winplat/src/inventory.rs`):** Start-menu `.lnk`, Uninstall registry, PATH tools, Steam `libraryfolders.vdf`/`.acf`, and Epic `.item` discovery.

## Observed Measurements & Verification
- `cargo test -p mesh-cas -p mesh-profile -p mesh-exec -p mesh-launch`: all unit tests passed.
- `cargo test -p mesh-agent` (including `acceptance_e2e`, `e2e_tier1_features`, `e2e_tier2_boundaries`, `e2e_tier3_pairwise`, `e2e_tier4_scenarios`): all passed after adding `LOCALAPPDATA` to `ENV_ALLOWLIST` in `apps/mesh-agent/src/local.rs` (resolving Python 3.14 Windows hang).
- `cargo clippy -p mesh-cas -p mesh-profile -p mesh-exec -p mesh-launch -- -D warnings`: **0 warnings, 0 errors**.

## Known Issues / Open Items
- Two-PC fresh-install zero-config acceptance (including live Steam/Epic game redirect) requires a multi-node Windows lab run.
