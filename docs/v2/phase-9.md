# Mesh-Compute v2 — Phase 9: Kernel Pre-Launch Gate (`mesh-gate.sys`)

## Design Notes
- **Kernel Driver (`drivers/mesh-gate/`):**
  - `mesh-gate.c`, `mesh-gate.h`, `mesh-gate.inf`, `mesh-gate.vcxproj`, `BUILD_AND_SIGN.md`.
  - Registers `PsSetCreateProcessNotifyRoutineEx` (under ~1,000 lines, no policy in kernel, no network code in kernel).
  - Fast path: kernel verdict cache keyed by `(image_file_id, size, last_write_time)` with TTL.
  - Slow path: inverted-call IOCTL to `MeshAgent` with 100 ms hard timeout (fail-open `Allow` on timeout, service disconnect, safe mode, or protected system processes).
  - `AllowFrozen` placeholder redirect: service suspends the new process before returning, then either resumes locally, mirrors remote stdout/stderr + exit code, or terminates and launches a Class C stream.
- **User-Mode Client (`crates/mesh-winplat/src/gate_client.rs`):** `GateClient` with verdict cache, 100 ms fail-open budget, and IOCTL struct parity with `mesh-gate.h`.

## Observed Measurements & Verification
- `drivers/mesh-gate/abi_smoke_test.c` compiled with MSVC `cl.exe /W4 /WX` and passed: `mesh-gate ABI smoke test PASSED (QUERY=2640, CACHE_ENTRY=32, REPLY=32)`.
- `cargo test -p mesh-winplat gate_client`: `verdict_cache_hit_and_expiry` and `slow_resolver_fails_open_within_100ms_budget` passed.
- **WDK Status:** Windows SDK `10.0.26100.0` is installed; WDK kernel headers (`km/ntddk.h`) are not installed on this dev host, so `.sys` compilation, Driver Verifier, HLK signing, and 10,000-launch / 24-hour soak testing must be run in a WDK/EWDK build environment per [BUILD_AND_SIGN.md](../../drivers/mesh-gate/BUILD_AND_SIGN.md).
