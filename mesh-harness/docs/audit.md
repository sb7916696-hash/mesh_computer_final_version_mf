# Phase 0 Audit — `C:\REA-ClaudeCode\` before and after

Audited: Thursday, 23 October 2026 (local machine, Windows 11, PowerShell).
Addendum: Saturday, 25 October 2026 — tooling gate completion noted in the
"Environment findings" table below and in `docs/tooling.md` / `docs/progress.md`.

## Why an audit

An earlier session built a throwaway prototype (`rea-harness-app`) that validated harness
concepts (agent loop, tool round-trip, permission gate, SSE streaming, session JSONL,
provider dispatch). The master prompt supersedes it and requires a clean start under the
clean-room rule (section 1.1), so this audit records what was deleted, what was kept, and
what survives as *learnings* rather than as extracted artifacts.

## Deleted (project files only)

| Path | What it was | Disposition |
|---|---|---|
| `C:\REA-ClaudeCode\rea-harness-app\` | Prototype app: `server.mjs`, `agent.mjs`, `providers.local.json`, `sessions/*.jsonl`, `public/` UI | Deleted entirely |
| `C:\REA-ClaudeCode\harness-*.png` (7 files) | Playwright screenshots of the prototype UI | Deleted |
| `C:\REA-ClaudeCode\.playwright-mcp\` | Playwright MCP page snapshot artifacts | Deleted |
| `%TEMP%\opencode\claude-bundle-raw.js` | Raw bundle dump of the Claude Code CLI (RE artifact) | Deleted |
| `%TEMP%\opencode\demo-run.mjs` | Dev-provider SSE driver script | Deleted |
| `%TEMP%\opencode\test-rea-mcp.mjs` | REA MCP probe script | Deleted |

## Kept (untouched, by rule)

| Path | Why kept |
|---|---|
| `C:\REA-ClaudeCode\node_modules\@anthropic-ai\claude-code` | Read-only behavioral reference under the clean-room rule; never copied from |
| `C:\REA-ClaudeCode\package.json` / `package-lock.json` (root) | Belong to the reference install above; not part of the app |
| `C:\Users\sb791\.config\opencode\` | MCP server configuration (15 servers incl. `reverse-engineering`) |
| `C:\Users\sb791\.config\opencode\rea\` | REA MCP clone/build; must not be modified |

## Post-deletion workspace state

`C:\REA-ClaudeCode\` contains only: `node_modules/` (the Claude Code reference install),
`package.json`, `package-lock.json`, and this new app root `harness-studio\`.

## Environment findings

| Check | Result | Consequence |
|---|---|---|
| Node | v24.22.1 (>= 22 required) | OK |
| npm | 11.19.1 | OK |
| pnpm | not installed | npm workspaces (per master prompt fallback) |
| ripgrep (`rg`) | not on PATH at first audit; **now bundled** via `@vscode/ripgrep` 15.0.0 (full-path binary, doctor-verified) | `Grep` tool uses `require('@vscode/ripgrep').rgPath` |
| Visual Studio C++ toolchain | **absent** (node-gyp cannot compile native sources) | All native modules must ship prebuilt bindings: `better-sqlite3` works (prebuilds in npm tarball); do not add native deps that require source compilation here. |
| Port 4747 | free | Server binds `127.0.0.1:4747` |
| Live LLM credits | none available (OpenRouter key returns clean 402; fake Gemini key returned clean `INVALID_ARGUMENT`) | Provider tests use HTTP error-shape fixtures + a scripted dev-provider test fixture; live-provider verification deferred until keys/credits exist |

## Prior-session learnings carried forward (as patterns to re-implement, not code)

- SSE event stream + REST command split works well for a single local user.
- A pending-permission card that suspends a specific tool call and resumes on approval is
  the right interaction model; it worked end-to-end in the browser.
- A `todos` SSE event should fire on *every* todo change, not only on some tool results.
- Frontend event handlers must be try/caught per event so one bad event can't kill a stream.
- A scripted "dev provider" fixture is the only offline way to drive full-loop e2e tests;
  it will be a test fixture inside `packages/harness` (not a provider a user can select),
  plus a UI-visible demo provider only if testing needs it.
- Background servers die when the harness session restarts; always re-check the port and
  restart after edits (the master prompt's dev-server rule).

## Decisions taken in Phase 0 (defaults, flagged to user)

1. **Package manager:** npm workspaces (pnpm absent).
2. **WebSearch backend:** pluggable and off by default until a backend is chosen.
3. **Key validation:** on save, call a cheap authenticated endpoint (`GET /v1/models`
   where available, else a 1-token completion); if valid, fetch the full model catalog and
   label free vs. paid (pricing from OpenRouter natively; curated tiers + `unknown`
   labels elsewhere).
4. **Clean-room supersedence:** the earlier REA string-extraction work on the Claude Code
   bundle is superseded; all specs will be written from public docs + black-box observation.
