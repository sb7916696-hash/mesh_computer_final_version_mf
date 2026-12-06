# Mesh-Compute v2 — Phase 8: Experimental (Opt-In, Off by Default)

## Design Notes & Findings
- **PV-Lite vs. PV-Full:** PV-Lite (`crates/mesh-exec/src/pv_lite.rs`) handles manifest-based staging, path mapping, and a ProjFS lazy-hydration skeleton with a configurable miss budget on wired/5 GHz links. PV-Full user-mode API hooks remain off by default and restricted to explicit allowlists (never loaded into protected, anti-cheat, or system processes).
- **ProjFS vs. Cloud Files API (ADR-004):** ProjFS is implemented as the lazy-fallback skeleton in `pv_lite.rs`; Cloud Files API remains an alternative for slow-backing-store scenarios.
- **User-Mode Checkpointing Spike:** No general Windows CRIU equivalent exists; only restartable/chunkable re-execution and Freeze-Decide-Resume are supported in production v2.

## Observed Measurements & Verification
- `cargo test -p mesh-exec`: `pv_lite` manifest, path-mapping, and miss-budget tests passed.

## Known Issues / Open Items
- Experimental features remain opt-in and disabled by default (`auto_offload` uses PV-Lite).
