# THE-VEL engineering report — Part 1: the harness

This is a code-level handover for an engineer who will work on THE-VEL. Part 1 covers the harness:
the engine, tools, safety layers, providers, server, storage and UI. It leaves out the Universal
Router. [Part 2](PART2_UNIVERSAL_ROUTER.md) covers the router, which plugs into the harness
as one more model provider.

Paths are relative to `harness-studio/`. Line numbers were taken on 2026-11-09 (branch
`router-cli-connection-hardening`, commit `9f6f754`) and drift as the code changes.

---

## 1. What the harness is

THE-VEL is a local coding-agent harness in the style of Claude Code, built from three parts:

- **A loop.** A model streams text and tool calls. THE-VEL runs the tools under its own rules and
  sends the results back. This repeats until the model stops.
- **A server.** One Node process (Fastify) on `127.0.0.1:4747` serves both the REST/SSE API and
  the built React UI.
- **Everything local.** Sessions, transcripts, checkpoints and usage are kept in SQLite under
  `~/.harness/data/`. Keys are kept in the OS keyring, or in an AES-256-GCM vault file. No
  telemetry is sent.

The harness has one invariant everyone must keep (`packages/harness/src/loop/agent-loop.ts:1-7`):

> The history never contains a `tool_use` without its matching `tool_result`. Provider APIs reject
> the next request if one is missing.

Every path that ends a step early must keep it: abort, loop guard and errors. Each one writes
synthetic `tool_result`s rather than leave a dangling call.

## 2. Repository layout

npm workspaces (`package.json`, Node >= 22, ESM, TypeScript 5.9):

| Package | Lines (src) | Role |
|---|---|---|
| `packages/shared` | ~1.0 k | zod schemas: canonical message blocks (`messages.ts`), HTTP DTOs (`dtos.ts`, `extensions.ts`), constants (`BIND_HOST`, `DEFAULT_PORT=4747`, `VERSION`). |
| `packages/providers` | ~2.8 k | Model adapters behind one interface; converts vendor wire formats to a normalized `ProviderEvent` stream. |
| `packages/harness` | ~16.3 k | The engine: agent loop, tools, permissions, hooks, checkpoints, compaction, skills, subagents, MCP client, LSP, plugins, CLI (`thevel`). |
| `packages/server` | ~13.8 k | Fastify app: sessions runtime, SSE hub, vault, auth, routes, terminal, browser, **and the Universal Router** (`src/router/`, Part 2). |
| `packages/web` | ~10.7 k | React UI (Vite), served by the server at `/`. |
| `packages/test-support` | 155 | A stand-in provider used only by tests; the app can't reach it. |

The dependency direction is strict: `shared → providers → harness → server → (web over HTTP)`.
The harness never imports the server.

Scripts (root `package.json`):

| Command | What it does |
|---|---|
| `npm start` | Runs `scripts/start.mjs`: builds if output is missing, then runs `packages/server/dist/start.js --port 4747 --ui-dir packages/web/dist`. |
| `npm run start:background` | Same as `npm start`, detached. On Windows it runs through `scripts/run-hidden.vbs`, which gives the server one hidden console. `start-thevel.vbs` does the same on double-click. |
| `npm test` | Builds, then runs every workspace's vitest suite. Current: server 286, harness 276, providers 113. |
| `npm run lint` | `eslint packages`. |
| `npm run test:e2e` | Playwright browser suite in `packages/web/tests/e2e`. |
| `npm run doctor` | Environment check. |

## 3. The canonical message model (`packages/shared/src/messages.ts`)

Every provider, the store and the UI exchange the same shape:

```ts
CanonicalMessage = { id: string; role: "user" | "assistant"; blocks: Block[]; meta?: {...} }
Block =
  | { kind: "text"; text }
  | { kind: "thinking"; text; signature? }            // signature: Anthropic thinking replay
  | { kind: "image"; mediaType; data64 }
  | { kind: "tool_use"; toolUseId; toolName; input }
  | { kind: "tool_result"; toolUseId; content: (text|image)[]; isError?; meta? }
```

`tool_result` blocks travel in a **user** message, Anthropic-style. Adapters convert them to each
vendor's format (OpenAI `role: "tool"` messages, Gemini `functionResponse` parts, and so on).

## 4. Providers (`packages/providers`)

### 4.1 The contract (`src/types.ts:296`)

```ts
interface ProviderAdapter {
  id; displayName; capabilities: { vision, thinking, tools, batch };
  listModels(ctx): Promise<ModelInfo[]>;
  testConnection(ctx): Promise<{ ok; latencyMs; error? }>;
  stream(req: HarnessModelRequest, ctx: ProviderAuthContext, signal): AsyncIterable<ProviderEvent>;
  countTokens?(req, ctx): Promise<number>;
}
HarnessModelRequest = { model, system?, messages: CanonicalMessage[], tools?: ToolSchema[],
                        maxTokens?, temperature?, stopSequences?, metadata? }
ProviderEvent =
  | text-delta | thinking-delta(signature?) | tool-call(id, name, argsDelta)
  | usage(inputTokens, outputTokens, callId?, source?, includesAgentOverhead?)
  | answered-by(appId, modelId, transport, modelSource?)   // who REALLY answered (router uses it)
  | finish(reason) | error(ProviderError{kind, status?, detail, retryAfterMs?})
```

Keys never reach an adapter as values. `ProviderAuthContext.getSecret(keyId)` reads the vault at
call time, and `baseUrlOverride` and `extraHeaders` support custom profiles.

`ProviderErrorKind` (`types.ts:111`) is `auth | payment_required | rate_limit | …`, mapped from
HTTP status by `classifyProviderStatus`. The loop's retry and failover logic depends on this
mapping (§5.4).

### 4.2 Adapters (`src/adapters/`)

| File | Notes |
|---|---|
| `anthropic.ts` | Messages API SSE, thinking blocks with signatures (`usesLegacyThinking`). |
| `openai-style.ts` | The shared streaming core for every OpenAI-compatible wire format (`streamOpenAIStyle`, `buildOpenAIMessages`). Text-only user content is joined into one string, because OpenRouter rejected two text parts. |
| `openai.ts`, `openrouter.ts`, `zai.ts` | Thin profiles over `openai-style`. |
| `openai-compat.ts` | Built per custom profile from settings (`OpenAICompatProfile`). Not registered globally. |
| `gemini.ts` | `generateContent` streaming; `buildGeminiContents`. |
| `ollama.ts` | NDJSON streaming to a local Ollama. |

`createDefaultRegistry()` (`src/index.ts`) registers anthropic, openai, gemini, openrouter, zai and
ollama.

Other files:
- `registry.ts`: the static model catalog and catalog overrides.
- `directory.ts`: the "add a provider" directory shown in the UI.
- `normalize-tools.ts`: turns tool schemas from zod into JSON-schema draft-07, then into each
  vendor's tool format.
- `json-tool-fallback.ts`: for models with no native tool calling. The model is told to answer
  with fenced JSON, the JSON is parsed and validated against the offered tools, and one repair
  prompt is sent if it is malformed.
- `sse.ts`: SSE and NDJSON readers.

## 5. The agent loop (`packages/harness/src/loop/`)

### 5.1 `AgentLoop` (`agent-loop.ts:143`)

It is built once per session runtime (server) or per CLI run. The key constructor options
(`AgentLoopOptions`, `agent-loop.ts:63`) are:

- `provider`, `auth`, `model`: what to call.
- `tools: BuiltinTool[]`, `systemPrompt`, `workspaceRoot`, `history?` (rehydrated from SQLite).
- `config`: `maxTurns` (server: 60), `budgetFraction` (0.8), `parallelReads` (6),
  `providerRetries` (3) and `loopGuardLimit` (3).
- Safety collaborators: `permissions`, `hooksRunner`, `checkpointer`, `spill`, `store`, `sessionId`.
- Interaction engines: `questions` (AskUser) and `planEngine` (ExitPlanMode approval).
- `subagents`, `depth` (Task nesting is capped at 2).
- `onModelLimit` (failover to another model), `onModelSuccess` (stats), `reviewAction` (a second
  opinion before risky calls), `drainQueuedMessages` (messages the user typed mid-run).
- `onEvent: EmitFn`: every runtime event; the server forwards these to SSE.

### 5.2 One run: `run(userText)` → `runTurns()` (`agent-loop.ts:600`, `:660`)

`run` fires the `UserPromptSubmit` hook, which may block or add context, then pushes the user
message. `runTurns` repeats this cycle until it returns:

1. **Abort check.** If aborted, emit `turn.completed{cancelled}` and return.
2. **Queued messages.** `injectQueuedMessages()` takes anything the user sent mid-run.
3. **Budget.** `checkBudget(history, contextWindow, 0.8, overhead)` (`context/budget.ts`) estimates
   tokens at about 4 characters per token. Overhead is the system prompt plus tool schemas.
   - If over the threshold: fire the `PreCompact` hook, run
     `compactHistory({ messages, window, summarizer, focus })`, replace history with
     `[summary, ...retainedTail]`, persist the summary row, and call `setCompactedUpTo`.
   - Emit `compaction.started/completed` and `context.budget`.
4. **Build the request** (`agent-loop.ts:756-777`):
   - In plan mode, only `read` and `session` tools are offered (`categoryOf`). The rest are never
     shown to the model.
   - `offeredTools(modeTools, loadedTools)` offers MCP tools as names only, inside one
     `LoadTools` tool, until the model loads them (`tool-loader.ts`). This saved about 143 k
     tokens per request in a measured three-server setup.
   - `messages = truncateToolResultsForRequest(history without provider-failure notes, 30_000)`:
     each tool result is cut to 30 k characters *in the request only*. History keeps the full
     text.
   - `metadata.thinking` and `metadata.effort` are set from the model and session.
5. **Stream** `provider.stream(request, auth, signal)` into a `StreamAssembler` (`:1114`). The
   assembler collects text, thinking and tool-call argument fragments in order, then
   `finalize()` yields assistant blocks.
   - Emits `message.delta`, `thinking.delta`, `tool_call.*` and `model.answered` (from
     `answered-by`).
   - Each usage event becomes a `usage.call{callId, answeredBy, source}`. Only one usage row is
     written per `callId`.
6. **Retry and failover** (§5.4).
7. **Persist** the assistant message, with `meta.answeredBy` (the app and model that really
   answered).
8. **No tool calls** means the run may be finished. Before stopping:
   - **Queued messages:** if the user sent anything mid-run, continue.
   - **Thinking but no answer:** nudge the model once (`MAX_EMPTY_REPLIES`).
   - **Unbacked claim:** `challengeUnbackedClaim` makes the model prove a claim like "done, I
     wrote X" when it ran no tool.
   - **Stop hook:** a `Stop` hook may ask for more work, once per run.
   - Otherwise emit `turn.completed{stop}`.
9. **Tool calls** go to `executeToolCalls(...)` (§6), with a per-call context carrying:
   - the session store and todo callback;
   - the subagent runner (`spawnRunner`);
   - the questions and plan engines, and the mode.

   The results are pushed as one user message.
10. **Loop guard** (`loop-guard.ts`): the same tool with the same input failing three times in a
    row gives `turn.completed{loop_guard}` and an explanatory assistant message.
11. **`maxTurns` reached:** stop with `max_turns`.

Stop reasons (`runtime-events.ts`): `stop | cancelled | error | loop_guard | max_turns`.

### 5.3 Runtime events (`runtime-events.ts`)

The full event union is the contract between the engine and the server. It includes:

- turn and message events: `turn.started/completed`, `message.delta`, `thinking.delta`;
- tool events: `tool_call.started/delta/ready`, `tool_result.recorded`;
- usage and context: `usage.updated`, `usage.call`, `model.answered`, `context.budget`;
- permissions and plans: `permission.requested/resolved`, `question.requested/resolved`,
  `plan.approval_requested/resolved`, `mode.changed`;
- `todos.updated`, `checkpoint.created`, `compaction.started/completed`;
- `subagent.event/completed`;
- `provider.retry`, `model.switched`.

### 5.4 Errors, retries, failover (`agent-loop.ts:744-918`)

- **Transient errors before any output.** Rate limits and 5xx (`isTransientProviderError`) are
  retried up to `providerRetries` times. The wait is exponential from 1 s, or `retryAfterMs`,
  capped at 65 s. Each wait emits `provider.retry`.
- **Never retried after output.** A partly streamed answer can't be replayed without duplicating
  what the user already saw.
- **Availability faults.** `classifyFault` (`routing/faults.ts`) recognizes quota, rate, busy and
  unreachable. On one, `switchAfterFault` asks `onModelLimit` for another model. The run continues
  on the new model with the same history and emits `model.switched`.
- **Request too large.** `REQUEST_TOO_LARGE` triggers `compactNow(window = 50% of the current
  size)` and a retry, at most `MAX_SHRINKS` times.
- **Rejected tool name.** When a service rejects a made-up tool name (`REJECTED_TOOL_CALL`), a
  reminder listing the real tool names is injected and the step is retried, a bounded number of
  times.
- **Anything else** is stored as an assistant note prefixed `Provider stream error:`, hidden from
  later requests by `isProviderFailureMessage`. The run then ends with `stopReason: "error"`.

### 5.5 Subagents (`Task` tool, `agent-loop.ts:406` `spawnRunner`)

- `resolveAgent(name)` comes from `subagents/registry.ts`. Built-in agents
  (`subagents/builtins.ts`) win over `.harness/agents/*.md` and `.claude/agents/*.md`.
- The child gets its own `AgentLoop`, with:
  - `depth + 1` (a hard cap of 2);
  - the tool subset its frontmatter allows;
  - the parent's process registry;
  - its own child session id.
- The child's events are wrapped as `subagent.event`.
- The parent receives the child's last assistant text as the tool result.

## 6. Tool execution pipeline (`loop/turn-executor.ts`)

`partitionBatches(calls, tools, parallelReads)` puts up to 6 consecutive read-only calls into one
parallel batch. Every mutating call runs alone, in order. For each call
(`executeToolCalls`, `:113`):

1. **Permission.** `permissions.check(...)` returns `allow`, `deny` (the reason goes back to the
   model) or `ask`. An `ask` **suspends on a promise** until the UI answers `allow_once`,
   `allow_session`, `allow_project` or `deny`. With no UI (headless), it is auto-denied.
2. **PreToolUse hooks.** These may block (exit 2) or rewrite the input (`updatedInput`, chained
   through each matching hook).
3. **Review.** The optional `review(toolName, input)` gives a second opinion.
4. **Validation.** The input is checked against the tool's zod schema. A failure becomes an
   `isError` result, so the model can correct itself.
5. **Checkpoint.** For mutating tools, `checkpointer.snapshotCall(turnId, targetPath)` runs first
   (§8.2) and emits `checkpoint.created`.
6. **Execute.** `tool.execute(input, ctx)` runs, with the abort signal, a per-tool timeout and a
   process registry.
7. **Size limit.** Output over 30 000 characters (`EXECUTED_RESULT_MAX_CHARS`) is written to the
   spill store (`context/spill.ts`): `<dataDir>/spill/<session>/<toolUseId>.txt`. The result
   keeps the start, the end and a "Read lines N–M of this file" hint.
8. **PostToolUse hooks** add annotations; `PostToolUseFailure` fires on errors.

Results always come back in call order. **Nothing throws.** Every failure becomes an `isError`
tool result.

## 7. Tools (`packages/harness/src/tools/`)

`createBuiltinTools()` (`tools/index.ts`) returns this set:

| Tool | File | Key behavior |
|---|---|---|
| Read | `read.ts` | Text with line numbers and ranges. Images return as image blocks. Records which files were read (Edit requires it). |
| Write | `write.ts` | Whole-file write inside the workspace. |
| Edit | `edit.ts` | Exact-string replace. The file must have been Read this turn (`ctx.readFiles`); the old string must be unique (or `replace_all`). |
| NotebookEdit | `notebook.ts` | Edits `.ipynb` cells. |
| Glob | `glob.ts` | fast-glob. Folders are included and marked (`markDirectories`), so "delete everything" can see them. |
| Grep | `grep.ts` | Bundled ripgrep (`@vscode/ripgrep`). |
| Bash | `bash.ts` | Shell from `shell.ts` (Git Bash or PowerShell on Windows). Timeout 120 s default, 600 s max; at the timeout the command moves to the background instead of being killed. Process-tree kill on abort. Environment cleaned by `sanitizeChildEnv`. |
| BashOutput / KillShell | `background-shells.ts` | Background shell management. |
| WebFetch | `webfetch.ts` | `assertPublicUrl` (SSRF guard) on every redirect hop, HTML to text. |
| WebSearch | `websearch.ts` | DuckDuckGo's HTML endpoint (no key needed), falling back to its lite page. |
| TodoWrite | `todo.ts` | Persists todos and emits `todos.updated`. |
| Skill | `skill.ts` | Loads a skill's full SKILL.md body on demand. |
| Task | `task.ts` | Starts a subagent (§5.5). |
| AskUser | `ask-user.ts` | Suspends on `QuestionEngine` until the UI answers. |
| ExitPlanMode | `exit-plan.ts` | Suspends on `PlanApprovalEngine` with the plan as markdown. |
| Lsp | `lsp.ts` | Diagnostics, definitions and hover through `lsp/manager.ts` (one language server per language, started lazily). |
| Memory | `context/auto-memory.ts` | Notes the agent keeps between sessions (user-enabled). |
| Computer | `computer.ts` | Desktop control. Only when the *user's* settings enable it, and it always asks. |
| Browser | `server/src/browser/controller.ts` | Headless Chromium shared with the Browser panel. Fresh profile, http(s) only. |
| `mcp__<server>__<tool>` | `mcp/manager.ts` | Bridged MCP tools, deferred until loaded (§5.2 step 4). |

The tool definition (`tools/registry.ts`) is a `BuiltinTool` with `name`, `description`, a zod
`params` schema, `isReadOnly`, `deferred?` and `execute(input, ctx): Promise<ToolOut>`. The
JSON-schema sent to the model is generated from the zod schema, so validation and the model's view
cannot drift apart.

`tools/paths.ts` `safeResolveInside` is the single path resolver: realpath, then a check that the
result is inside the workspace roots.

## 8. Safety layers

### 8.1 Permissions (`packages/harness/src/permissions/`)

Evaluation order (`engine.ts` header):

```
deny rules  >  ask rules  >  allow rules  >  workspace path guard  >  mode default
```

- **Rules** (`rules.ts`): the grammar is `Tool` or `Tool(specifier)`.
  - `Bash(git status)`, `Bash(npm:*)` (prefix) and `Bash(rm *)` (fnmatch). A command chain
    (`&&`, `;`, `||`) must match *every* segment.
  - Path tools take globs (`**` crosses directories) against the relative, absolute and basename
    forms of the path.
  - `WebFetch(domain:*.example.com)`.
  - `mcp__server__*`.

  Rules come from user, project and local settings (`load.ts`). Built-in deny rules
  (`builtinDenyRules`) protect sensitive files, and `sensitiveFileInCommand` catches them inside
  shell commands.
- **Modes** (`modes.ts`): `default | auto | acceptEdits | plan | bypass`. The default effect by
  category (`read | edit | bash | web | mcp | session | desktop`) is:

| Mode | read/session | edit | bash/web/mcp | desktop |
|---|---|---|---|---|
| default | allow | ask | ask | ask |
| acceptEdits | allow | allow | ask | ask |
| auto | allow | allow | allow, except destructive commands (`isDestructiveCommand`), which ask | ask |
| plan | allow | deny | deny, except `PLAN_BASH_ALLOWLIST` | deny |
| bypass | allow | allow | allow | ask |

  Every session starts in `default`. `bypass` is never implicit (spec 15 §S9).
- **Path guard** (`path-guard.ts`): every path argument is resolved with `fs.realpath`, which
  collapses symlinks and junctions. Anything outside the workspace roots needs a session-scoped
  approval for that absolute path. `../..` is judged by where it resolves, not by how it is
  written.
- **Approvals.** "allow for session" adds an in-memory rule; "allow for project" writes a rule to
  the project settings. Decisions are logged in the `permissions_log` table.

### 8.2 Checkpoints and revert (`sessions/checkpoints.ts`)

Before each mutating call, the target file is stored as a content-addressed blob at
`checkpoints/<session>/<ckptId>/blobs/<sha[:2]>/<sha>`. The manifest
`{ files: [{ path, sha256 | null }] }` is kept in SQLite. A `null` hash means the file did not
exist. `/revert` restores the exact bytes, deletes files that didn't exist, and recreates parent
folders. Files over `GUARD_MAX_BYTES` are skipped, and the skip is recorded.

### 8.3 Workspace trust (`permissions/workspace-trust.ts`)

A cloned folder's `.harness/settings(.local).json` can run commands (hooks, MCP servers,
`.lsp.json`), redirect keys (custom providers) and loosen permissions. None of this takes effect
until the user trusts the folder. Trust is a **fingerprint** of exactly those settings, so a later
`git pull` that changes them asks again. Skills, commands and memory files are only text, so they
stay available; any tool they lead to still goes through permissions.

### 8.4 Hooks (`hooks/events.ts`, `hooks/runner.ts`)

- **Events:** `SessionStart, Setup, InstructionsLoaded, ConfigChange, WorktreeCreate/Remove,
  UserPromptSubmit, PreToolUse, PostToolUse, PostToolUseFailure, Notification,
  Elicitation(Result), PreCompact, PostCompact, Stop, TaskCompleted, TeammateIdle,
  SubagentStart/Stop, SessionEnd, PermissionRequest, PermissionDenied`.
- **Config:** both the flat form and Claude Code's nested `{ PreToolUse: [{ matcher, hooks: [...]
  }] }` form are accepted, merged user → project → local.
- **Running:** a hook runs out of process with a JSON payload on stdin, including snake_case
  aliases (`tool_name`, `hook_event_name`) so existing Claude Code scripts work unchanged.
- **Exit codes:** 0 means parse the decision JSON from stdout; 2 means a hard block, with stderr
  sent to the model; anything else is a warning only. A timeout kills the process tree and counts
  as "no decision". Hooks can also be prompt- or agent-type, judged by the model
  (`evaluateHook`).

### 8.5 Process and network hygiene

- **Child environment** (`env.ts` `sanitizeChildEnv`): every child process is denied, by default,
  any variable shaped like a credential (`*_API_KEY`, `*_TOKEN`, `*_SECRET`, `*_PASSWORD`, …) and
  `HARNESS_*`.
- **Cancellation** (`loop/cancellation.ts`): a per-turn `ProcessRegistry`; `killTree(pid)` on
  abort; `composeSignals` merges abort with per-tool timeouts.
- **SSRF guard** (`net/ssrf.ts`): `assertPublicUrl` blocks loopback, RFC 1918, link-local, CGNAT,
  metadata IPs and IPv4 encoded inside IPv6. It checks the literal host *and* each DNS answer, and
  re-checks every redirect hop.

## 9. Context management

| Piece | File | Mechanism |
|---|---|---|
| Token estimate | `context/budget.ts` | ~4 characters per token over all blocks; threshold = `window × 0.8`, after overhead. |
| Request trimming | `budget.ts` `truncateToolResultsForRequest` | Tool results cut to 30 k characters in the request only. |
| Compaction | `context/compaction.ts` | When over the threshold: an LLM summary in fixed sections (Goal / Key decisions / Task list / Open files / Next steps), or an extractive fallback, plus a recent tail that never splits a `tool_use`/`tool_result` pair. `/compact [focus]` runs it manually. |
| Spill | `context/spill.ts` | Large outputs go to disk with a pointer the model can `Read` in slices. |
| Lazy MCP tools | `loop/tool-loader.ts` | Names only until loaded. |
| Memory files | `context/memory-files.ts`, `prompts/assembly.ts` | `AGENTS.md` (and `CLAUDE.md` compatibility) are put into the system prompt. |
| Project stack | `context/project-stack.ts` | Detects languages and frameworks for the prompt's environment section. |

**Known cost issue** (see `docs/PROJECT_STATUS.md` §5): each step re-sends the whole retained
history. OpenRouter usage on this machine shows about 900 k input tokens per call in long
sessions. Lowering this — an earlier compaction threshold for small-allowance models, and
summarizing old tool results — is the top open item.

## 10. Prompt assembly (`prompts/assembly.ts`)

`assembleSystemPrompt({ workspaceRoot, mode, skillBodies, userHome })` builds the system prompt
from these parts:

1. `DEFAULT_SYSTEM_PROMPT` (`prompts/system-prompt.ts`): identity and rules.
2. `MODE_INSTRUCTIONS[mode]`: Build, Accept edits, Plan, and so on.
3. The memory file (`AGENTS.md`). A hook can see which file was loaded (`InstructionsLoaded`).
4. Environment metadata (`collectEnvMeta`): OS, shell, date, git, project stack.
5. The skill catalog: id, name and description only. Bodies load through the `Skill` tool.
6. The output style (`prompts/output-styles.ts`), if one is selected.

The system prompt and tool list must stay **byte-identical between calls** so provider prompt
caching works. Per-prompt text, such as the router's brief, therefore goes into the user message,
not the system prompt (`server/src/router/models.ts` `withTaskBrief`).

## 11. Extensibility

| Feature | Files | Notes |
|---|---|---|
| Skills | `skills/skills.ts` | `SKILL.md` with frontmatter, from user and project `.harness/skills`, plus `.claude/skills` read for compatibility. Project wins over user. |
| Slash commands | `commands/` | `parseSlash`, then built-ins (`builtins.ts`), then custom `.md` commands with `$ARGUMENTS` (`custom.ts`), then MCP prompts. An unknown command is shown as an error and never starts a turn. |
| Subagents | `subagents/` | Built-in plus `.harness/agents/*.md`: frontmatter `{name, description, tools, model, maxTurns}`, with the body as instructions. |
| Plugins | `plugins/plugins.ts` | Claude Code plugin layout (`.claude-plugin/plugin.json`, `skills/`, `commands/`, `agents/`, `hooks/hooks.json`, `.mcp.json`), installed under `~/.harness/plugins/<name>`. Installing is the user's trust decision. `plugins/eval.ts` runs plugin eval suites. |
| MCP client | `mcp/manager.ts`, `mcp/config.ts`, `mcp/oauth.ts` | stdio, streamable-HTTP and SSE through `@modelcontextprotocol/sdk`. `${secret:KEY}` references are resolved from the vault at connect time. A crashed stdio server is reconnected exactly once. stdio connect timeout is 120 s. Remote servers sign in with OAuth (PKCE), with tokens kept in the vault. |
| Claude import | `compat/claude-import.ts` | Previews, then imports the user's Claude Code MCP servers and settings. |
| Schedules | `schedules.ts`, `server/src/schedules.ts` | `/loop`-style repeats; each run is a new session, and permissions are never bypassed. |
| Worktrees | `cli-runtime.ts` | `ensureWorktree`, `listWorktrees` and `removeWorktree` for isolated runs. |

## 12. Persistence (`sessions/sqlite-store.ts`)

The database is `~/.harness/data/harness.db` (better-sqlite3, WAL, busy retry). Tables:

| Table | Holds |
|---|---|
| `sessions` | id, workspace, title, mode, provider_id, model_id, agent_name, timestamps, compaction pointer |
| `messages` | canonical messages (blocks as JSON) in order (`seq`) |
| `tool_calls` | each call: state, args, output, error, parent (subagents) |
| `todos` | per-session todo list |
| `checkpoints` | manifests (§8.2) |
| `usage` | one row per model call: `call_id` unique, `provider_id`, `model_id`, tokens, `cost_usd`, `app_id`, `transport`, `source` (provider or agent-report), `note` |
| `permissions_log` | every permission decision |
| `sse_events` | the durable SSE event log, for replay |

Other data on disk, under `~/.harness/data/`: `checkpoints/`, `spill/`, `logs/server.log`, the
vault index and router state (Part 2).

## 13. The server (`packages/server`)

### 13.1 Startup (`src/start.ts`)

1. `parseArgs`: `[workspace] --host --port --ui-dir --open --auth-token --db --data-dir
   --vault-passphrase --allow-origin`.
2. `ensureGlobalHome` and `copyInstallSkills`: create `~/.harness` and copy the bundled skills.
3. `buildApp(...)` (`app.ts`), then `app.listen`.
4. In the background: `ctx.mcp.connectAll()`, `ctx.scheduler.start()`, and the router's agent
   preparation and connections (Part 2 §3).
5. Signal handlers for SIGINT, SIGTERM and SIGHUP close sessions, ACP sessions and the app.
   `unhandledRejection` and `uncaughtException` are logged and never fatal.
6. The browser opens through `rundll32 url.dll,FileProtocolHandler`, with no console window.

### 13.2 Fastify app (`app.ts`) and context (`context.ts`)

Order: CORS → `AuthGuard` `onRequest` hook → routes → error renderer and 404 → `onClose` teardown.

`createContext` (`context.ts`) builds one `ServerContext`:

- `vault`, `store` (SQLite), `registry` (providers), `hub` (SSE), `mcp`, `sessions`
  (`RuntimeManager`);
- the router objects: `routerSettings`, `modelPool`, `router`, `modelRouter`, `connections`,
  `bridge`;
- `workspace`, `settings`, `trust`, `terminals`, `browser`, `scheduler`, `catalog`, `dataDir`,
  `userHome`, `log`.

### 13.3 Session runtime (`session/manager.ts`)

`RuntimeManager` keeps one `SessionRuntime` per active session. A `SessionRuntime` owns:

- the long-lived collaborators: `PermissionEngine`, `HookRunner`, `TurnCheckpointer`,
  `QuestionEngine`, `PlanApprovalEngine`, `CommandRouter`, the skill and agent registries, and LSP.
  These survive UI reconnects, so a pending approval is never lost;
- a lazily built `AgentLoop` (`ensureLoop`, `:950`):
  1. resolves the provider (`resolveProvider`, `:1108`);
  2. builds the tool list: local tools first; MCP bridges are skipped on a name collision;
  3. assembles the system prompt;
  4. rehydrates history from SQLite;
  5. wires `onEvent → forward → hub.publish`.

  After an abort the loop is discarded, because its `AbortController` is spent. The next turn
  builds a new one from SQLite.
- turn submission (`runTurn`), which is fire-and-forget. The engine emits `turn.started` and
  `turn.completed` itself. A queue holds messages typed during a run. The runtime also handles
  `!command` shell turns, slash commands, compaction, revert, fork, mode and model changes, and
  usage recording (`recordUsage`, `costOf`).

`resolveProvider(providerId, model)` resolves one of three cases:

- `providerId === "router"`: a `RouterAdapter` (Part 2). **This is the one place the router joins
  the harness.**
- a custom OpenAI-compatible profile: an `OpenAICompatAdapter`, with `baseUrlOverride` and headers;
- otherwise the registry adapter, with the model from the static catalog or the provider's live
  list.

### 13.4 Streaming to the UI (`hub/`)

- `SseTranslator` (`hub/translator.ts`) maps engine events to the UI vocabulary. It synthesizes
  `message.started/completed`, removes duplicate `tool_call.started` events, folds
  suspension-resolved events into `session.updated`, and wraps subagent events.
- `SseHub` (`hub/hub.ts`):
  - per-session ids that only increase;
  - a 10 k in-memory ring buffer, with SQLite `sse_events` as the durable log;
  - `Last-Event-ID` replay; a `resync` when the requested id is older than the log;
  - snapshot-then-live attach that drops nothing;
  - heartbeats;
  - every payload scrubbed by the global `Redactor` (`vault/redactor.ts`) before it is stored or
    sent.
- `routes/events.ts` (`GET /api/sessions/:id/events`) takes over the raw socket and writes frames.

### 13.5 Security (`middleware/auth.ts`, `vault/`, `static.ts`)

- **Bind:** loopback by default. A non-loopback bind is refused without `--auth-token`.
- **Host and Origin checks** (`AuthGuard`) block DNS rebinding and CSRF. The bearer token is
  compared in constant time, and failures are rate-limited per address.
- **Vault:**
  - `KeyringStore` uses the OS credential store (service "HarnessStudio").
  - The fallback, `EncryptedFileStore`, is AES-256-GCM with a scrypt-derived key (N=2^17) and a
    `HSVLT1` header.
  - HTTP never returns secret values, only masked hints.
  - The redactor scrubs known secret values and token shapes from logs, SSE and errors.
- **Static UI:** traversal and dotfiles rejected, realpath containment, a strict CSP,
  `index.html` sent as no-store, and `/assets/*` as immutable.

### 13.6 HTTP API (`src/routes/`)

| File | Endpoints (main) |
|---|---|
| `health-workspace.ts` | `GET /api/health`, `/api/global-home`, `GET/PUT /api/workspace`, `/workspace/recent`, `/workspace/browse`, `/workspace/files`, `GET/POST/DELETE /api/workspace/trust` |
| `sessions.ts` | `GET/POST /api/sessions`, `GET/PATCH/DELETE /api/sessions/:id`, `/fork`, `POST /:id/messages` (submit), `/abort`, `/compact`, `/revert`, `/background`, `/send-now`, queue and upload deletes, `POST /api/permissions/:requestId`, `POST /api/questions/:questionId` |
| `events.ts` | `GET /api/sessions/:id/events` (SSE) |
| `providers.ts` | `GET/POST /api/providers`, `DELETE /:id`, `/:id/test`, `/directory`, `/custom` (+ the router's model source, Part 2) |
| `vault.ts` | `GET/POST /api/vault/keys` (hints only), `DELETE /api/vault/keys/:keyId` |
| `mcp.ts` | `GET/POST /api/mcp`, `DELETE /api/mcp/:name`, `/:name/restart`, `/:name/sign-out`, `/mcp/oauth/callback`, `PUT /api/mcp/secrets/:key`, `GET/POST /api/connectors` |
| `extensions.ts` | `/api/extensions`: skills, plugins (+ options), marketplaces (+ install), hooks, `import/claude` |
| `features.ts` | background processes, output styles, memory, LSP status, status line, schedules (CRUD and run now) |
| `panels.ts` | terminals (create, SSE events, input, resize, delete) and the browser (navigate, action, select, screenshot) |
| `settings.ts` | user and project settings documents |
| `catalog.ts` | `GET /api/catalog`: slash commands, agents |
| `router.ts` | the Universal Router (Part 2) |

The request and response bodies are zod schemas from `packages/shared/src/dtos.ts`, checked with
`parseBody` and `sendParsed` (`errors.ts`).

### 13.7 Other server modules

- **`terminal/controller.ts`:** user shells through node-pty (pipes if unavailable), with the
  cleaned environment and a bounded replay buffer.
- **`browser/controller.ts`:** one Playwright Chromium page shared by the Browser panel and the
  agent's `Browser` tool.
- **`uploads.ts`:** composer uploads copied to `.harness/uploads/<session>/`; 25 MiB per file;
  path-guarded.
- **`workspace.ts`, `workspace-state.ts`:** current and recent folders, and fuzzy file search.

## 14. The web UI (`packages/web/src`)

React and Vite, served from `packages/web/dist`.

- `lib/api.ts` is a typed REST client; `lib/events.ts` is the SSE client with `Last-Event-ID`
  resume.
- `store/session.ts` (969 lines) folds the SSE stream into a per-session view: messages, parts
  (`lib/parts.ts`), tool cards, approvals, todos, usage and `answeredBy`.
- `store/app.ts` holds app-wide state: providers, router, settings, workspace.
- Main components:
  - `Composer` (prompt, attachments, mode and model pickers);
  - `SessionStream`, `ToolCard`, `DiffView`;
  - `ApprovalStack` (permission, question and plan approvals);
  - `WorkPanel` (files, diff, terminal, browser);
  - `SettingsDrawer`;
  - `RouterSection` (Part 2);
  - `RoutePill` (the model that really answered);
  - `TrustDialog`.
- E2E tests are in `packages/web/tests/e2e/*.mjs` (Playwright).

## 15. The `thevel` CLI (`packages/harness/src/cli.ts`, `repl.ts`)

The same `AgentLoop` runs without the server, from a terminal:

- `thevel "task"` runs headless; asks become denies.
- `thevel` alone starts an interactive REPL (`repl.ts`) with session continuity from SQLite.
- `thevel mcp|plugin|worktree …` are management commands (`cli-manage.ts`).
- `thevel doctor` runs environment checks (`doctor.ts`).
- `--revert` reverts a session's checkpoints.

Provider and model come from the CLI's settings (`cli-runtime.ts`).

## 16. Testing

- Unit and contract tests live next to each package (`packages/*/tests`, vitest).
- The stand-in provider in `packages/test-support` scripts streams, tool calls and faults.
- Router tests use fake agents (`packages/server/tests/fixtures/`): `fake-acp-agent.mjs`,
  `fake-mcp-agent.mjs` and `fake-tui-agent.mjs`.
- Security suite: `npm run test:security`. Browser E2E: `npm run test:e2e`.

Results as of 9 November 2026:
- server: 286 tests passing;
- harness: 276 tests passing;
- providers: 113 tests passing;
- lint and typecheck: clean.

## 17. Where to start reading

1. `packages/harness/src/loop/agent-loop.ts` `runTurns`: the whole engine in one function.
2. `packages/harness/src/loop/turn-executor.ts`: what happens to every tool call.
3. `packages/harness/src/permissions/engine.ts` and `modes.ts`: why a call was allowed or asked.
4. `packages/server/src/session/manager.ts` `ensureLoop` and `resolveProvider`: how a UI session
   becomes a loop.
5. `packages/server/src/hub/`: how events reach the browser.
6. Then Part 2.
