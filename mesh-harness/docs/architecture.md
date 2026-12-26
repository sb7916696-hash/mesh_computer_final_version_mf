# Architecture

This document describes how Harness Studio is put together: the process model, the request and
agent-loop lifecycle, persistence, streaming, the provider boundary, and the security layers. It is
the map for contributors; behavior contracts live in `docs/spec/`.

## 1. Design goals

- **Local-first.** One Node process serves the API and the UI on loopback. No hosted control plane.
- **Provider-neutral.** The engine speaks canonical messages and normalized tool calls; adapters
  translate to and from vendor wire formats.
- **Crash-recoverable.** Transcripts, tool calls, todos, checkpoints, usage, and SSE events are
  persisted in SQLite, so a restart resumes rather than loses a session.
- **Testable without keys.** A stand-in provider in `packages/test-support`, which the app can't
  reach, drives the contract tests, fault tests and the browser E2E suite.
- **Secure by construction.** Secrets never enter the transcript or the browser; every child process
  and outbound fetch passes through explicit guards.

## 2. Package graph

```text
packages/shared      zod schemas, DTOs, canonical message types
      │
      ▼
packages/providers   adapters → normalized ProviderEvent stream
      │
      ▼
packages/harness     agent loop, tools, permissions, hooks, sessions, MCP, CLI
      │
      ▼
packages/server      Fastify routes, SSE hub, vault, runtime manager, static UI
      │
      ▼
packages/web         React UI (HTTP + EventSource only)
```

Dependencies point downward only. `harness` never imports `server`; `server` never imports
`web`. The UI knows nothing about provider wire formats — it consumes the REST DTOs and SSE events
from `shared`.

## 3. Process model

There is one long-lived Node process. `packages/server/src/start.ts` parses CLI flags, composes the
application with `buildApp()`, and listens on `127.0.0.1:4747` by default.

Inside the process:

- **Fastify** owns HTTP, CORS, error rendering, and static files.
- **AuthGuard** (`middleware/auth.ts`) runs as an `onRequest` hook before any body is parsed.
- **ServerContext** (`context.ts`) is the composition root: settings, vault, SQLite store, provider
  registry, model catalog, SSE hub, MCP controller, and the per-session `RuntimeManager`.
- **RuntimeManager** lazily creates one runtime per session. A runtime owns the `AgentLoop`, the
  permission engine, hook runner, question/plan-approval engines, MCP bridged tools, and the
  cancellation tree.
- **AgentLoop** is the only component that talks to providers. Tools are executed by the turn
  executor, never by adapters.

`app.addHook("onClose", …)` tears down runtimes (killing child process trees), MCP clients, the SSE
hub, and the SQLite handle, so `Ctrl+C` leaves nothing behind.

## 4. Startup paths

Two entry points share the same app factory:

1. **`npm start` → `scripts/start.mjs`** — production launcher. Builds if `packages/server/dist` or
   `packages/web/dist/index.html` is missing, spawns the server with `--ui-dir` and `--open`,
   forwards signals, and exits with the child's status. `HARNESS_NO_OPEN=1` suppresses the browser.
2. **`packages/server/src/start.ts`** — server CLI. Flags: `[workspace]`, `--host`, `--port`,
   `--ui-dir`, `--open`/`--no-open`, `--auth-token`, `--db`, `--data-dir`,
   `--vault-passphrase`, `--allow-origin` (repeatable).

`buildApp()` registers CORS, the auth hook, API routes, then the optional static UI catch-all, then
the error and 404 handlers. Static routes are registered after API routes; Fastify's router prefers
exact paths over the `/*` wildcard, so `/api/*` is never shadowed.

## 5. Request lifecycle (send a prompt)

```text
POST /api/sessions/:id/messages
  → AuthGuard (Host, Origin, optional bearer token)
  → zod body validation (shared schema)
  → RuntimeManager.require(id).sendMessage()
  → append user message + persist
  → AgentLoop.run(turn)
       → build request (system prompt, compacted history, tool schemas)
       → adapter.stream(request)  ──► ProviderEvent stream
       → text/thinking deltas → message parts → SSE
       → tool-call deltas → assembled calls → turn executor
            → permission engine (mode + rules + path/sensitive-file guards)
            → PreToolUse hooks
            → tool execution (Read/Write/Edit/Glob/Grep/Bash/WebFetch/Todo/…)
            → PostToolUse hooks
            → tool result part + tool_call state persisted
       → repeat until finish (stop / max turns / aborted)
  → usage row, session updated_at, Stop hooks
  → SSE `turn.finished`
```

Every runtime event is published through the SSE hub and appended to `sse_events` in the same order,
which is what makes reconnect/replay correct.

## 6. Transcript model

The engine stores **parts**, not a flat string. A message has an ordered array of blocks:

- `text`
- `thinking` (with optional signature)
- `tool_use` (id, name, input)
- `tool_result` (toolUseId, output, isError, duration)

Part-based storage lets the UI render tool cards inline, lets the engine rebuild provider-specific
messages losslessly, and lets checkpoint/compaction operate on stable boundaries. Canonical message
schemas live in `packages/shared/src/messages.ts`.

## 7. Persistence

SQLite (`better-sqlite3`) lives at `<dataDir>/harness.db` (`HARNESS_DATA_DIR`, otherwise
`~/.harness/data`). On first start, data from the old `%APPDATA%/HarnessStudio` or
`~/.config/HarnessStudio` folder is copied there and the original is left alone. Tests use `:memory:`.

| Table | Contents |
|---|---|
| `sessions` | workspace, title, mode, provider/model, agent, compaction watermark, metadata |
| `messages` | role, sequence, `blocks_json` (parts) |
| `tool_calls` | parent call, tool, args, state, timings, error, output |
| `todos` | per-session TodoWrite state |
| `checkpoints` | turn checkpoint manifests (path → hash) for `/revert` |
| `usage` | token counts and cost per message |
| `permissions_log` | every permission decision, rule, and user feedback |
| `sse_events` | ordered event log for replay (`Last-Event-ID`) |

Writes are synchronous and transactional per logical operation. The store has no global mutable
cache; runtimes read history from it on hydration.

Checkpoints guard against unbounded manifests (`GUARD_MAX_BYTES`) and revert only files inside the
session workspace. Reverting restores checkpointed content, deletes files created after the
checkpoint, and reports skipped paths.

## 8. Streaming (SSE)

`GET /api/sessions/:id/events` hijacks the reply and writes `text/event-stream`. The hub performs a
snapshot-then-live handshake:

1. If `Last-Event-ID` (header or query) is present, replay persisted events after that id.
2. Otherwise send a `snapshot` event describing the current session state.
3. Attach the live sink. Each event carries a monotonically increasing `id`.
4. Heartbeats keep intermediaries from timing out idle streams.

If the client's cursor is too old (events pruned), the hub sends a fresh snapshot and a resync
marker instead of silently skipping state. Event names and payloads are validated by shared schemas.

## 9. Provider boundary

`packages/providers` exposes a single streaming interface:

```ts
interface ProviderAdapter {
  id: ProviderId;
  stream(request: HarnessModelRequest, auth: ProviderAuthContext): AsyncIterable<ProviderEvent>;
  listModels?(auth): Promise<ModelInfo[]>;
  testConnection(auth): Promise<{ ok: boolean; latencyMs: number; error?: string }>;
}
```

`ProviderEvent` is one of `text-delta`, `thinking-delta`, `tool-call`, `usage`, `finish`, `error`.
Adapters never see permissions, hooks, files, or the UI. The engine never sees vendor JSON.

Normalization covers:

- Anthropic content blocks and `tool_use`/`tool_result` pairs.
- OpenAI/OpenRouter/Z.ai/Ollama `chat/completions` deltas and `tool_calls` assembly.
- Gemini `contents`/`functionCall`/`functionResponse`.
- Providers that emit tool calls as JSON in text (`json-tool-fallback.ts`).

Error mapping (`auth`, `rate_limit`, `overloaded`, `context_overflow`, `invalid_request`, `network`,
`aborted`) is provider-agnostic and drives retry/backoff and UI messaging.

See [providers.md](providers.md) for the adapter table and how to add one.

## 10. Tools, permissions, hooks

**Tools** are registered in `packages/harness/src/tools/`. Each tool declares a zod parameter schema;
`toProviderToolSchemas()` converts it to draft-07 JSON Schema for the model. Tools receive a
`ToolContext` with the workspace root, an `AbortSignal`, a read-file cache, and the process registry.

| Tool | Purpose |
|---|---|
| `Read`, `Write`, `Edit` | File inspection and mutation (path-guarded). |
| `Glob`, `Grep` | Workspace search (bundled ripgrep). |
| `Bash` | Shell execution with process-tree cancellation. |
| `WebFetch` | SSRF-guarded HTTP fetch converted to text. |
| `TodoWrite` | Structured task list persisted per session. |
| `Skill` | Load a skill body on demand. |
| `Task` | Launch a subagent. |
| `AskUser` | Ask a question and suspend the turn. |
| `ExitPlanMode` | Submit a plan for approval. |

**Permissions** combine a mode (`default`, `acceptEdits`, `plan`, `bypass`) with ordered allow/deny
rules. `deny` always wins. Sensitive files and paths outside the workspace are hard-denied. Plan mode
allows read/session tools and a narrow Bash allowlist; bypass can only be enabled by an explicit user
action, never by a project settings file.

**Hooks** are external commands configured per event (`SessionStart`, `UserPromptSubmit`,
`PreToolUse`, `PostToolUse`, `PreCompact`, `Stop`, `SubagentStop`, `SessionEnd`). A JSON payload is
written to stdin. Exit `0` parses a decision (`allow`/`block`, `updatedInput`, `additionalContext`),
exit `2` hard-blocks (stderr is shown to the model), other codes warn. Timeouts kill the process tree
and count as no-decision.

## 11. Context management

- **Budgeting** estimates tokens and truncates oversized tool results before a request
  (`context/budget.ts`).
- **Spill** writes very large outputs to disk and leaves a head/tail preview (`context/spill.ts`).
- **Compaction** summarizes older history at safe message boundaries and advances the session's
  `history_compacted_up_to` watermark (`context/compaction.ts`). Manual compaction is
  `POST /api/sessions/:id/compact`; automatic compaction runs before the budget is exhausted.
- **Loop guard** detects repeated identical tool calls and stops runaway loops.

## 12. Skills, subagents, MCP

- **Skills** are discovered from user and project roots, scanned for frontmatter, and loaded on
  demand by the `Skill` tool.
- **Subagents** are markdown agent definitions; `Task` launches one with its own prompt and tool
  subset. Depth is bounded.
- **MCP** servers are configured in settings (`mcpServers`) as `stdio`, `streamable-http`, or `sse`.
  The server-side `McpController` connects lazily, bridges MCP tools into the registry, exposes
  health/restart endpoints, and shuts children down with the app. MCP env/header values must be
  `${secret:KEY}` vault references; plaintext secrets are rejected at parse time.

## 13. HTTP surface

All bodies are validated with zod. Errors use `{ error: { code, message } }` with stable codes.
Authentication is required only when a bearer token is configured (mandatory for non-loopback binds);
`/api/health` stays reachable.

| Area | Endpoints |
|---|---|
| Health/workspace | `GET /api/health`, `GET|PUT /api/workspace`, `GET /api/workspace/files` |
| Sessions | `GET|POST /api/sessions`, `GET|PATCH|DELETE /api/sessions/:id`, `POST …/fork`, `POST …/messages`, `POST …/abort`, `POST …/compact`, `POST …/revert` |
| Streaming | `GET /api/sessions/:id/events` |
| Approvals | `POST /api/permissions/:requestId`, `POST /api/questions/:questionId` |
| Providers | `GET /api/providers`, `POST /api/providers/:id/test`, `POST /api/providers/custom` |
| Catalog | `GET /api/catalog` |
| Vault | `GET /api/vault/keys`, `POST /api/vault/keys`, `DELETE /api/vault/keys/:keyId` |
| MCP | `GET|POST /api/mcp`, `DELETE /api/mcp/:name`, `POST /api/mcp/:name/restart` |
| Settings | `GET|PUT /api/settings` |

## 14. Static UI serving

`packages/server/src/static.ts` mounts `packages/web/dist`:

- Hashed `/assets/*` are served `public, max-age=31536000, immutable`.
- `index.html` is `no-store`, so a rebuild appears on reload.
- Unknown extension-less paths fall back to `index.html` (client routing).
- Missing assets return JSON 404, never the HTML shell.
- `/api/*` is never served from disk.
- Traversal, encoded traversal, dotfiles, and symlinks escaping the root are rejected.
- Every response sets CSP, `X-Content-Type-Options`, `X-Frame-Options: DENY`,
  `Referrer-Policy: no-referrer`, `Cross-Origin-Opener-Policy`, and
  `Cross-Origin-Resource-Policy`.

The UI talks to the API on the same origin, so no CORS configuration is needed in production.

## 15. Security layers

| Layer | Implementation |
|---|---|
| Network origin | Loopback bind + Host/Origin validation (`middleware/auth.ts`). |
| Auth | Optional constant-time bearer token, failure rate limit. |
| Secrets | OS keyring or AES-256-GCM file vault; values resolved at call time only. |
| Redaction | `vault/redactor.ts` scrubs tokens from logs, errors, and SSE payloads. |
| Child env | `env.ts` strips credential-shaped variables before spawning hooks/MCP. |
| Outbound HTTP | `net/ssrf.ts` blocks private/link-local/metadata ranges; `WebFetch` uses it. |
| Files | `permissions/path-guard.ts` confines writes to the workspace; sensitive-name rules deny keys, env files, and cloud credentials. |
| Modes | Project settings can never enable bypass. |
| MCP | Vault-reference-only secrets. |
| Logs | Redacting file logger; no secret values on disk. |

Details and test evidence: [security-report.md](security-report.md).

## 16. Failure and recovery

- Adapter errors surface as classified events; retryable kinds back off using `Retry-After`.
- Abort cancels the turn's `AbortSignal`, kills Bash/MCP process trees, and persists the partial
  transcript with a `turn.aborted` event.
- A restart hydrates sessions from SQLite; in-flight turns are marked interrupted, and the UI can
  resume with a new prompt.
- SSE reconnects replay from the last event id or receive a fresh snapshot.
- Checkpoints make destructive edits reversible per turn.

## 17. Verification map

| Gate | Command | What it covers |
|---|---|---|
| Build | `npm run build` | All TypeScript packages + Vite bundle. |
| Unit/integration | `npm test` | shared, providers, harness, server suites. |
| Infrastructure | `npm run doctor` | Node, ripgrep, ast-grep, Playwright, MCP SDK, SQLite, keyring, port, REA. |
| Harness E2E | `npm run verify:harness` | Agent loop, tools, permissions, sessions, MCP, CLI. |
| Security | `npm run test:security` | 65 tests across 12 security suites (serial). |
| Packaged app | `npm start` | Build check, UI at `localhost:4747`, SPA fallback, SSE. |
| CLI doctor | `npx harness doctor` | Required environment checks from the packed bin. |
