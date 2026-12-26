# Installation Guide

## Prerequisites

- Rust toolchain (stable, >= 1.80) with `rustfmt` and `clippy`
- (Optional) Node.js + npm for desktop frontend
- (Optional) Tauri CLI for desktop app

## Build from source

```sh
git clone <repo-url> mesh-compute
cd mesh-compute
cargo build --workspace
```

## Run daemon

```sh
cargo run -p mesh-daemon
```

The daemon reads `config/default.toml`. Override via `MESH_CONFIG` env var.

## Run CLI

```sh
cargo run -p mesh-cli -- --help
```

## Desktop app (optional)

```sh
cd apps/desktop/frontend
npm install
npm run build
cd ../src-tauri
cargo tauri dev
```

## Configuration

Edit `config/default.toml` for ports, database path, security defaults, and pressure thresholds. Database migrations in `migrations/` are applied on first run.

## Troubleshooting

- Port conflicts: daemon auto-falls back within `port_fallback_start..port_fallback_end`.
- Discovery issues: ensure mDNS multicast is allowed on the LAN.
- Build errors: run `rustup update stable` and `cargo clean`.