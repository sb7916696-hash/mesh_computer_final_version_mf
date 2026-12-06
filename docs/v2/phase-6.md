# Mesh-Compute v2 — Phase 6: Stream Tier (Class C)

## Design Notes
- **Stream Orchestrator (`crates/mesh-stream/src/orchestrator.rs`):**
  - Enforces worker readiness: Sunshine/Apollo installed and healthy, hardware encoder (NVENC/AMF/QSV), unlocked interactive session, application installed in `mesh-winplat::inventory`, explicit worker-owner stream consent, and network filter (`RTT < 20 ms`, `>= 30 Mbit/s`).
  - Enforces default kernel anti-cheat compatibility safeguard (Class D unless overridden in advanced settings).
  - Manages Apollo/SudoVDA virtual-display pairing, Moonlight client launch, encode latency/bitrate monitoring, and teardown on exit.

## Observed Measurements & Verification
- `cargo test -p mesh-stream`: all unit tests passed.
- `cargo clippy -p mesh-stream -- -D warnings`: **0 warnings, 0 errors**.

## Known Issues / Open Items
- Live Sunshine/Apollo + Moonlight end-to-end streaming session requires two Windows hosts with a hardware encoder and unlocked interactive session.
