# Mesh-Compute v2 — Phase 5: LLM Tier (Class B)

## Design Notes
- **Gateway (`crates/mesh-llm/src/gateway.rs`):** Ollama and OpenAI-compatible HTTP/SSE proxy with streaming cancellation and per-request routing.
- **Layer-Split Planner (`crates/mesh-llm/src/planner.rs`, `crates/mesh-profile/src/llm_memory.rs`):** KV-cache + weights + 1 GiB overhead memory model (`vram_free - 512 MiB` headroom), greedy proportional layer assignment + integer repair minimizing slowest stage + link latency, preferring fewest nodes and wired/5 GHz links.
- **mTLS RPC Tunnel (`crates/mesh-llm/src/tunnel.rs`):** Runs `llama.cpp` `rpc-server` bound strictly to loopback (`127.0.0.1`) and tunnels traffic over mTLS (`mesh/rpc/1`) with per-session ephemeral port and token.

## Observed Measurements & Verification
- `cargo test -p mesh-llm`: all unit tests passed.
- `cargo clippy -p mesh-llm -- -D warnings`: **0 warnings, 0 errors**.

## Known Issues / Open Items
- Live `OLLAMA_HOST` redirect and multi-node temperature-0 token parity check against a single-device reference require multi-node GPU lab hardware.
