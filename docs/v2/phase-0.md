# Mesh-Compute v2 — Phase 0 Plan & Architecture Notes

## Phase 0 Scope
- Scaffold all v2 crates (`mesh-winplat`, `mesh-classifier`, `mesh-profile`, `mesh-cas`, `mesh-net`, `mesh-exec`, `mesh-adapters`, `mesh-llm`, `mesh-stream`, `mesh-sim`, `mesh-ha`, `apps/mesh-launch`) with pinned dependencies.
- **mTLS & Room CA (`mesh-net`):** Ephemeral/persistent Room CA via `rcgen`, per-node ECDSA/Ed25519 certs via `rustls`, QUIC transport (`quinn`) with ALPNs `mesh/cas/1`, `mesh/stream/1`, `mesh/rpc/1`, rejecting unauthenticated clients.
- **HMAC Beacons & PAKE Pairing (`mesh-net`):** Signed UDP `:50000` discovery beacons (`hmac`/SHA-256 via `ring::hmac`), SPAKE2-style ephemeral ECDH P-256 + HKDF zero-knowledge pairing with 2-minute expiry and 5-attempt rate limit.
- **Native Windows Telemetry (`mesh-winplat`):** PDH (`\Processor Information(_Total)\% Processor Utility`, `% of Maximum Frequency`, `GPU Adapter Memory`, `GPU Process Memory`, `GPU Engine`), `GlobalMemoryStatusEx` + `GetPerformanceInfo` + `CreateMemoryResourceNotification`, DXGI adapter info, dynamic NVML loading, `GetSystemPowerStatus`, `GetLastInputInfo`, `SHQueryUserNotificationState`. Target: within 5% of Windows Task Manager.
- **Safe Mode, Kill Switch & IFEO Reconciliation (`mesh-winplat`, `mesh-agent`):** Fail-open harness, crash-loop detector (3 crashes in 10 min disables interception), startup removal of stale `MeshManaged=1` registry keys when not joined to a room.
- **Baseline Regression Tests:** `/20` directed subnet broadcast & discovery, `SINGLE` admin `admin_agent_node_id` authorization, UI offload gate routing.

## Pinned Dependencies Added (with Justifications)
| Crate | Version | Justification |
|---|---|---|
| `windows` | `0.58.0` | Native Win32 telemetry (PDH/DXGI/Power/Input/Shell), Job Objects, restricted tokens, named pipes, firewall/registry (sole Win32 boundary in `mesh-winplat`). |
| `blake3` | `1.8.9` | Content-addressed hashing and Merkle tree verification in `mesh-cas` and `mesh-adapters`. |
| `fastcdc` | `3.2.1` | Pure-Rust content-defined chunking (256 KiB–4 MiB) for large model/input blobs (>64 MiB). |
| `rcgen` | `0.13.2` | Room CA and short-lived node certificates for mTLS (`quinn` / `rustls` / `tonic`). |
| `openraft` | `0.9.26` | Coordinator state-machine Raft replication for 3+ voter nodes (`mesh-ha`), pinned on 0.9 line per spec. |
| `ferrisetw` | `1.2.0` | Real-time ETW `MeshProcWatch` process/thread/image/file tracing session. |
| `rand_chacha` | `0.3.1` | Seeded deterministic PRNG for `mesh-algorithms` and `mesh-sim` replay. |
| `proptest` | `1.12.0` | Property-based invariants for `mesh-algorithms` (never over-commit, deterministic placement, DRF convergence, anti-starvation). |
| `tempfile` | `3.27.0` | Isolated temporary directories in CAS, sandbox, and integration tests. |
