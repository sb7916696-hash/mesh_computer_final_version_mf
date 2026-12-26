# Tooling inventory

Recorded at Phase 0 (2026-10-23); completed & verified 2026-10-25.

## RE / analysis toolkit

| Tool | Version | Path | Verification | Notes |
|---|---|---|---|---|
| REA (rea-agents) | 6.7.0 | `C:\Users\sb791\.config\opencode\rea\scripts\rea.mjs` | `node rea.mjs --version` → `6.7.0`; CLI has `doctor` mode | Wired into OpenCode as the `reverse-engineering` MCP server. Authorized targets only: our own build output, OpenCode, MCP SDK packages. **Never** against `@anthropic-ai/claude-code`. Ghidra not required (no third-party native binary inspection needed — better-sqlite3 ships working prebuild bindings). |
| ripgrep | 15.0.0 | `node_modules\@vscode\ripgrep-win32-x64\bin\rg.exe` (bundled via `@vscode/ripgrep` devDependency; not on system PATH) | `rg --version` → `ripgrep 15.0.0 (rev 3a612f88b8)` | `Grep` tool gets a guaranteed binary path via `require('@vscode/ripgrep').rgPath`. |
| ast-grep | 0.51.0 | `node_modules\@ast-grep\cli\sg.exe` (workspace devDependency `@ast-grep/cli`) | `sg --version` → `ast-grep 0.51.0` (`sg` deprecated alias; use `ast-grep`) | Structural TS/React analysis of OpenCode components. |

## Protocol inspection

| Tool | Version | Verification | Notes |
|---|---|---|---|
| `@modelcontextprotocol/sdk` | 2.12.0 (inspector) | `import('@modelcontextprotocol/sdk/client/index.js')` OK | MCP stdio/HTTP client + server SDK, used from Phase 5. |
| `@modelcontextprotocol/inspector` | — | workspace devDependency installed | CLI/web inspector for testing MCP servers. |
| Fake LLM/SSE server for tests | — | `packages/test-support/fake-llm-server.mjs` | Deterministic wire-format inspection. |

## Build / test / native

| Tool | Version | Verification | Notes |
|---|---|---|---|
| Node.js | 24.22.1 | doctor check (>= 22 satisfied) | — |
| npm | 11.19.1 | package manager (pnpm absent → npm workspaces) | npm 11 `allowScripts` gating active: approved `@ast-grep/cli`, `@modelcontextprotocol/inspector`, `better-sqlite3`, `esbuild` postinstall scripts via `npm install-scripts approve`. |
| TypeScript | ^5.9.3 | `npm run build` passes all 5 workspaces | strict, NodeNext (`tsconfig.base.json`) |
| better-sqlite3 | 13.0.3 | in-memory create/insert/select roundtrip OK | Prebuilt bindings ship in the npm tarball; **no Visual Studio C++ toolchain on this machine** (node-gyp source build is unavailable — relies on the packaged prebuilds; documented workaround). |
| `@napi-rs/keyring` | installed | `Entry` setPassword/getPassword/delete roundtrip via Windows Credential Manager OK | Exports `Entry`/`AsyncEntry` classes (not top-level functions). |
| Playwright + Chromium | Chromium 156.0.8078.4 (v1248) at `%LOCALAPPDATA%\ms-playwright\chromium-1248\chrome-win64\chrome.exe` | `chromium.executablePath()` exists | UI e2e from Phase 7. |

## Verification log

- 2026-10-23 — Phase 0 baseline (Node 24.22.1 / npm 11.19.1 / TS 5.9); scaffold builds.
- 2026-10-25 — All Phase 0 gate tools installed and verified. `npm run build` passes; `npm run doctor` = 11/11 ok (see `docs/progress.md`).
