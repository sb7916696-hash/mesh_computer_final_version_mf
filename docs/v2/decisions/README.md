# Mesh-Compute v2 — Architecture Decision Records (`OPEN` Items)

- **ADR-001 (Coordinator HA 2-node vs 3+ node):** Pin `openraft` on the `0.9` line for 3+ voting nodes; use primary + warm-standby lease promotion with worker reconciliation for 2-node clusters.
- **ADR-002 (PAKE Pairing):** Implement zero-knowledge PAKE handshake over P-256 / Curve25519 + HKDF-SHA256 (`ring` / `spake2`) replacing plain 6-digit HTTP verification, retaining 2-minute TTL, single-use, and 5-attempt rate limit.
- **ADR-003 (MSVC Toolchain Closure):** Do NOT redistribute full MSVC toolchains automatically in v2 (default `no` per §11.3b); require MSVC/SDK installation advertised in worker capability manifest, while supporting portable single-binary `tool_closure` transfers (e.g. `ffmpeg.exe`).
- **ADR-004 (Lazy Virtualization: ProjFS vs Cloud Files API):** Implement ProjFS provider skeleton + miss-budget tracker for wired/5 GHz links behind Phase 8 experimental opt-in; PV-Lite manifest staging + path mapping is the default Phase 2–4 engine.
- **ADR-005 (Experimental LLM RPC Backend):** Default to `llama.cpp` `rpc-server` bound strictly to loopback behind mTLS QUIC tunnel (`mesh/rpc/1`); keep adapter interface pluggable for future backends once license/Windows build stability is confirmed.
