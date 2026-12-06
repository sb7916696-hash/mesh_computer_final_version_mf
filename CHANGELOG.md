# Changelog

All notable changes for **Mesh-Compute v2** are documented here per phase.

## [Unreleased]

### Fixes
- Remote offload no longer stalls forever. The coordinator's claim path accepted only already-assigned tasks or a subset of pending ones, so a registered device that was not polling silently stranded work. Nodes now record `last_poll_ms` and only nodes that have polled within the last 15 s are scheduling candidates; work assigned to a node that does not start within 45 s is requeued to `PENDING` instead of dead-ending.
- LAN room scan no longer takes seconds per discovery reply. The daemon shelled out to roughly 3 PowerShell child processes (~6 s) inline on every UDP discovery reply while the scanner waited only 1200 ms. LAN interface facts are now cached and refreshed in the background every 30 s; a discovery reply to `127.0.0.1:50000` returns in ~109 ms.
- Discovery now keeps the port a room announces. The scanner previously discarded it and probed 8080, so a room on any other port was unreachable; it now probes the exact announced endpoint.
- Donation on battery no longer blocks all work. The default minimum battery percent was 60 while the admission policy required 30, and `PUT /v1/policy` never persisted the donation floor. The default is now 30 and the donation fields are persisted.
- Network reset now requires authorization. The reset endpoints had no role check, so any worker could wipe the room. Reset now requires a loopback caller or a registered admin node, and the desktop shell passes `?node_id=` so a legitimate host reset over LAN still works.
- Quitting the host no longer destroys the room on a network blip. The shutdown handler asked the coordinator for the network mode and fell back to `SINGLE`, the destroy-the-room branch, whenever that call failed; it now falls back to `MULTIPLE` and leaves the room running. The quit path also sends `?node_id=` on its room and reset calls, which the new authorization rule requires.

### Changes
- One network model instead of two. The internal `MULTIPLE` mode is now the only mode the app creates or defaults to, and network reset restores `MULTIPLE`. `SINGLE` (administrator-only submission) is still accepted by the daemon but never selected, because under `SINGLE` a worker cannot submit its own work, so nothing could ever be offloaded back to the host. The mode selector is gone from the UI.
- Native task payloads are validated up front. A payload must be either `{"program": ..., "args": [...]}` or a single `{"command": "..."}` string. Combining both previously dropped `args` and ran a different program (a bare `cmd` that waited on stdin until the timeout); it is now rejected at submit time with `400` and a message naming the two accepted shapes, instead of being queued, assigned and burning a worker attempt. The executor keeps the same check as a backstop.
- Full UI redesign: token-based stylesheet, flat panels, small corner radii, one accent colour, setup-first first run, one compact live health indicator instead of gauge walls, and workload-agnostic task bookkeeping. Removed the QR-code pairing panel and the "submit task via offload" and benchmark-dispatch controls. The worker view no longer offers host-only room administration.
- Removed about 1,600 lines of never-imported views and pruned dead API surface from the frontend service layer. The frontend bundle went from 284 kB to 254 kB (83 kB to 77 kB gzipped).

## [v2.0.0] - 2026-12-04
### Phase 0: Foundations and Safety
- Created `docs/v2/CURRENT_STATE.md`, `docs/v2/verify-log.md`, `docs/v2/decisions/README.md`, and `docs/v2/phase-0.md`.
- Pinned v2 dependencies in root `Cargo.toml` (`windows 0.58.0`, `blake3 1.8.9`, `fastcdc 3.2.1`, `rcgen 0.13.2`, `openraft 0.9.26`, `ferrisetw 1.2.0`, `rand_chacha 0.3.1`, `proptest 1.12.0`, `tempfile 3.27.0`).
- Implemented `mesh-net` (Room CA via `rcgen`, mTLS QUIC via `quinn`/`rustls`, HMAC-signed UDP `:50000` beacons, SPAKE2-style P-256 + HKDF PAKE pairing).
- Added safe-mode `/v1/pause`, `/v1/resume`, `/v1/panic`, `/v1/decide`, `/v1/decisions`, `/v1/coverage`, `CrashLoopGuard`, and `mesh panic` CLI.
- Added `scripts/demos/phase0-verify.ps1` and regression tests for `/20` discovery, `SINGLE` admin authorization, and UI threshold gating.

### Phase 1: Always-On Observe, Classify, Relieve
- Implemented `crates/mesh-winplat` (`telemetry`, `watcher`, `governor`, `inventory`) with PDH/DXGI/NVML/Win32 telemetry, ETW `MeshProcWatch` (`ferrisetw` with unelevated fail-open), Job Object IOCP limits, Freeze/Thaw with 2s dead-man timer, and relief ladder.
- Implemented `crates/mesh-classifier` (`pe.rs` + rule/trait pipeline for A1/A2/B/C/D).
- Added decision log and coverage breakdown UI in `apps/desktop/frontend/src/components/OverviewView.tsx`.

### Phase 2: Remote Execution v1 (Class A1) & Zero-Config Gate
- Implemented `crates/mesh-cas` (BLAKE3 store, Merkle input trees, FastCDC >64 MiB chunking, QUIC peer transfer).
- Implemented `crates/mesh-profile` (t-digest quantiles, P95 x 1.15 admission, progress extractors, online node calibration).
- Implemented `crates/mesh-exec` (`executor`, `pv_lite` manifest/path-mapping/ProjFS skeleton, `sandbox` restricted token + job limits + ACL jail + firewall rules).
- Implemented `apps/mesh-launch` IFEO proxy launcher (`DEBUG_ONLY_THIS_PROCESS` bypass + fail-open) and `mesh-winplat::ifeo` startup reconciliation.
- Fixed `ENV_ALLOWLIST` in `apps/mesh-agent/src/local.rs` to preserve `LOCALAPPDATA` so Python 3.14 on Windows does not hang under cleared environments.

### Phase 3: Scheduler v2 & Discrete-Event Simulator
- Implemented `crates/mesh-algorithms` v2 modules (`v2_scheduler`, `ledger`, `cost_model`, `drf`, `backfill`, `preemption`, `gang`, `phi_accrual`) and `tests/v2_properties.rs` (`proptest` invariants).
- Implemented `crates/mesh-sim` (`engine`, `trace`) comparing Scheduler v2 against Baseline v1 (`mean=16456.4ms, p95=31803ms, owner_disruptions=0` vs `mean=18061.5ms, p95=78808ms, owner_disruptions=2`).

### Phase 4: Chunkable Adapters (Class A2)
- Implemented `crates/mesh-adapters` (`ffmpeg`, `blender`, `build`, `python_map`, `test_shard`, `generic_shard`) with LPT ordering, 30x/10s minimum chunking, resume, and BLAKE3 action cache keys.

### Phase 5: LLM Tier (Class B)
- Implemented `crates/mesh-llm` (`gateway` Ollama/OpenAI SSE proxy, `planner` layer-split with KV-cache memory model, `tunnel` loopback `rpc-server` behind mTLS `mesh/rpc/1`).

### Phase 6: Stream Tier (Class C)
- Implemented `crates/mesh-stream` (`orchestrator` for Sunshine/Apollo + SudoVDA readiness, consent gating, and Moonlight session lifecycle).

### Phase 7: Coordinator High Availability
- Implemented `crates/mesh-ha` (`election`, `raft_store` on `openraft 0.9.26`, `standby` 2-node failover, and worker lease reconciliation).

### Phase 8: Experimental (Opt-In)
- Documented PV-Full hook boundaries, ProjFS lazy hydration miss-budget design, and Cloud Files API / user-mode checkpointing notes.

### Phase 9: Kernel Pre-Launch Gate (`mesh-gate.sys`)
- Authored `drivers/mesh-gate` (`mesh-gate.h`, `mesh-gate.c`, `mesh-gate.inf`, `mesh-gate.vcxproj`, `BUILD_AND_SIGN.md`, `abi_smoke_test.c`) using `PsSetCreateProcessNotifyRoutineEx` with fail-open verdict cache and 100 ms timeout.
- Implemented `crates/mesh-winplat/src/gate_client.rs` and verified user-mode ABI parity (`QUERY=2640, CACHE_ENTRY=32, REPLY=32`).

