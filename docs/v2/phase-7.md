# Mesh-Compute v2 — Phase 7: Coordinator High Availability

## Design Notes
- **Coordinator Election (`crates/mesh-ha/src/election.rs`):** Prefers stable, wired, AC-powered nodes over battery-powered or pressured laptops.
- **Raft Replication (`crates/mesh-ha/src/raft_store.rs`):** Uses `openraft` pinned at `0.9.26` for 3+ voting nodes, replicating node registry, task table, resource ledger, and policies.
- **2-Node Standby Failover (`crates/mesh-ha/src/standby.rs`):** Primary + warm-standby lease promotion with worker reconciliation (`reconcile` rebuilds ledger from workers' active leases before accepting new placements).

## Observed Measurements & Verification
- `cargo test -p mesh-ha`: all unit tests passed (election, Raft state-machine replication, standby failover, and worker reconciliation).
- `cargo clippy -p mesh-ha -- -D warnings`: **0 warnings, 0 errors**.

## Known Issues / Open Items
- Multi-node physical network partition and coordinator kill chaos test requires a 2–3 node Windows lab run.
