# Architecture Decision Records (ADRs)

Mesh-Compute ADRs. Each record states the decision, context, and consequences.

## ADR-001: Rust + Tokio as core platform

**Status:** Accepted
**Context:** Need memory-safe, high-throughput concurrent daemon with low overhead on heterogeneous LAN nodes.
**Decision:** Implement core in Rust with Tokio async runtime, Tonic gRPC, Quinn QUIC.
**Consequences:** Single static-ish binary, no GC pauses, compile-time safety; longer compile times, steeper contributor curve.

## ADR-002: gRPC control plane, QUIC data plane

**Status:** Accepted
**Context:** Control traffic needs typed, versioned RPCs; data traffic needs low-latency, multiplexed streams and NAT traversal.
**Decision:** Use gRPC over TLS for control/metadata; QUIC for bulk data transfer and streaming.
**Consequences:** Two transports to secure/maintain; clear separation of concerns; better performance for artifacts.

## ADR-003: SQLite (WAL) per-node storage

**Status:** Accepted
**Context:** Need zero-ops embedded database per node, no external DB dependency.
**Decision:** rusqlite bundled SQLite in WAL mode with per-node DB file.
**Consequences:** Simple deployment; limited horizontal write scaling (acceptable for LAN scale); migration scripts in `migrations/`.

## ADR-004: mDNS + 6-digit pairing for discovery

**Status:** Accepted
**Context:** LAN discovery must work without central server or DNS config; pairing must be user-verifiable.
**Decision:** mDNS/DNS-SD discovery plus secure 6-digit pairing with verifier hash and fingerprint exchange.
**Consequences:** Works offline on LAN; pairing UX required; no internet dependency.

## ADR-005: Scheduler chooses local first

**Status:** Accepted
**Context:** Remote execution must justify overhead; avoid unnecessary network use.
**Decision:** `single_worker_first` + predicted earliest completion time; offload only if expected gain >= 15%.
**Consequences:** Conservative offloading; predictable behavior; may under-utilize remote nodes in marginal cases.

## ADR-006: Optional sidecar runtimes

**Status:** Accepted
**Context:** LLM/distributed inference, game streaming, distcc, Ray, WASM are heavy and niche.
**Decision:** Keep core daemon minimal; integrate via optional sidecars (Prima.cpp, Ollama, Sunshine, distcc, Ray, Wasmtime).
**Consequences:** Smaller core; more integration surface; sidecars versioned independently.

## ADR-007: Tauri desktop, no embedded web server

**Status:** Accepted
**Context:** Desktop app needs native OS integration with small footprint.
**Decision:** Tauri 2.x + React/TS frontend; LLM harness exposed as loopback proxy only.
**Consequences:** Small bundle; Rust security boundary; frontend build complexity.

## ADR-008: Per-node governance modes

**Status:** Accepted
**Context:** Clusters may be single-owner or collaborative.
**Decision:** Support `MASTER_SLAVE` and `DEMOCRACY` governance modes persisted in `clusters`.
**Consequences:** Flexible ownership; authorization logic must branch on mode.