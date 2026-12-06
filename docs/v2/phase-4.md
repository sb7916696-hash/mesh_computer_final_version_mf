# Mesh-Compute v2 — Phase 4: Chunkable Adapters (Class A2)

## Design Notes
- **Adapters (`crates/mesh-adapters`):**
  - `ffmpeg.rs`: Keyframe/scene-aligned segment splitting (30–120 s target, 10 s minimum, 30x overhead rule), LPT ordering, resume from completed chunks.
  - `blender.rs`: Frame-range coalescing and single-heavy-frame tile splitting.
  - `build.rs`: Compiler invocation splitting (`cl.exe`, `rustc`, `clang`) with BLAKE3 action-cache keys while keeping linking local.
  - `python_map.rs`, `test_shard.rs`, `generic_shard.rs`: Parameter-sweep coalescing, duration-balanced test sharding, and size-based generic file sharding.

## Observed Measurements & Verification
- `cargo test -p mesh-adapters`: **7 passed, 0 failed**.
- `cargo clippy -p mesh-adapters -- -D warnings`: **0 warnings, 0 errors**.

## Known Issues / Open Items
- Live 4-minute multi-node FFmpeg transcode speedup (>= 1.6x) requires multi-node Windows lab verification.
