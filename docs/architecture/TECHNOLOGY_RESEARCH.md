# Mesh-Compute Technology Research

## Core Stack

| Component | Technology | Version |
|---|---|---|
| Language | Rust | 1.100 (stable) |
| Async runtime | Tokio | 1.40 |
| gRPC | Tonic | 0.12 |
| QUIC | Quinn | 0.11 |
| HTTP/IPC | Axum | 0.7 |
| Storage | rusqlite (bundled SQLite) | 0.32 |
| Discovery | mDNS/DNS-SD | 0.11 |
| Desktop | Tauri | 2.x |
| Frontend | React + TypeScript + Tailwind | 18 / 5 / 3.4 |

## External Integrations (optional, sidecar)

- Prima.cpp (distributed LLM inference)
- Ollama / llama.cpp (local LLM)
- Sunshine/Moonlight (game streaming)
- distcc/Icecream (distributed compilation)
- Ray (Python distributed tasks)
- Wasmtime (sandboxed WASM)

All sidecar integrations are optional and not bundled into the core daemon.
