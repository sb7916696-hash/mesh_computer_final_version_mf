# Spec 8 — MCP Client Manager

Status: draft (Phase 1) | Master prompt: §5/§7.4 | Owner: `packages/harness/src/mcp/`

## Purpose

Connect to user-configured MCP servers (stdio, streamable-http, sse), bridge their
tools/resources/prompts into the harness with sanitized names, enforce permissions on
bridged tools, and keep health/reconnect optics honest.

## Config (`.harness/settings.json → mcpServers` and stored in `config.json`)

```jsonc
{
  "mcpServers": {
    "filesystem": { "type": "stdio",
      "command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "."],
      "env": { "Authorization": "${ secret:MCP_FS_TOKEN }" },        // vault ref (S10)
      "cwd": ".", "timeoutMs": 30000 },
    "cloud": { "type": "streamable-http", "url": "https://example.com/mcp",
               "headers": { "Authorization": "Bearer ${ secret:CLOUD_KEY }" } }
  }
}
```

`${ secret:KEY }` resolves from the vault at connect time (never persisted plaintext).

## Data Shapes (TypeScript/Zod)

```ts
const SanitizedToolName = z.string().regex(/^mcp__[a-z0-9_-]+__[a-z0-9_-]+$/);
interface BridgedTool { server: string; originalName: string; bridgedName: string;
                        inputSchema: JSONSchema; readOnlyHint: boolean; }
```

## Bridging contract

| MCP surface | Harness exposure |
|---|---|
| tools → `mcp__<server>__<tool>` (server/tool sanitized `[a-z0-9_-]`) | ToolDefinition w/ `isReadOnly` from annotation (`readOnlyHint`), default false |
| resources | `Read` via special path scheme `@mcp:<server>:<uri>` (permission ask) |
| prompts | slash commands `/mcp__<server>__<prompt>` (spec 7) |

## Lifecycle

Per session (lazy): connect → initialize (SDK Client: `@modelcontextprotocol/sdk`) →
`tools/list` (+ periodic refresh) → bridge. Health: `connected | error | connecting`
surfaced via REST + UI. Crash (stdio close) → ONE auto-reconnect attempt (exponential
backoff 2 s); second failure = server marked dead until manual restart endpoint
(`POST /api/mcp/:name/restart`).

## Permission mapping

Bridged tool call → permission engine with `mcp__server__tool` against rules
(`mcp__filesystem__*`), default **ask** when `isReadOnly` is false/unknown; allow default
only for declared readOnly + rule allow. Hooks match bridged names too (spec 4).

## Execution flow (tool call)

1. zod-validate tool input against server-provided `inputSchema` (draft-07 → zod-rest).
2. Pipeline like built-ins: permission → PreToolUse → execute: `session.callTool` with
   timeout 120 s (configurable) → truncate output → PostToolUse.
3. Text content parts → `tool_result` text blocks; `image` parts → image blocks.
4. `isError = true` → isError result; model sees server message.

## Edge Cases & Failure Modes

- Name collisions across servers → first-registered wins, warning.
- tool list empty → mark server healthy via Six registrar? no — record empty; /mcp shows.
- Stdio server emits huge log on stderr → ring buffer capped discipline (S11).
- streamable-http 401 after OAuth-less header render → status error with reason, no retry
  storm (single auto-retry on network error only).
- server shutdown mid-call → structured error tool_result; auto-reconnect only on process
  exit (not per-call failure).
- Secrets in argv → shell escaping; never include resolved secret in logs (redactor).

## Authorized Sources

- MCP specification (modelcontextprotocol.io, modules: core, client features: sampling/prompts/tools/resources; transports: stdio, streamable-http).
- `@modelcontextprotocol/sdk` (permissive open source) — allowed white-box target.
- Master prompt §7.4 MCP manager requirements.
