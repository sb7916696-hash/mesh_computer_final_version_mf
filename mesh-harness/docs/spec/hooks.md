# Spec 4 — Hooks

Status: draft (Phase 1) | Master prompt: §5/§7.4 (Hook runner) | Owner: `packages/harness/src/hooks/`

## Purpose

Run user-defined shell commands/HTTP endpoints (out-of-process) at 8 lifecycle events;
allow hooks to approve, block (with feedback), or mutate tool inputs; honor exit-code
semantics; enforce timeouts; and merge hook configs from user/project/local scopes.
Clean-room: contract copied from the *public* hooks documentation (allowed source),
not from any bundle.

## Hook events (Harness Studio supports 8)

| Event | Fires when | Can block? |
|---|---|---|
| `SessionStart` | session created/resumed (after memory load) | no |
| `UserPromptSubmit` | user prompt accepted, before turn | yes (block → prompt rejected w/ reason shown) |
| `PreToolUse` | before each tool call | yes |
| `PostToolUse` | after tool completes (success or fail split: `PostToolUseFailure` step folded into `PostToolUse` payload w/ `error?` field) | no (feedback only) |
| `PreCompact` | before context compaction | no (context injection) |
| `Stop` | main agent turn ends | no (feedback) |
| `SubagentStop` | a Task subagent turn ends | no |
| `SessionEnd` | session teardown | no |

## Data Shapes (TypeScript/Zod)

```ts
const HookConfig = z.object({
  event: z.enum([...8 above]),
  matcher: z.string().optional(),    // tool name glob for tool events; "*" default
  command: z.string(),               // executable path; args separate (exec form)
  args: z.array(z.string()).optional(),
  timeout: z.number().default(15),   // seconds (master prompt: 15s)
});
// stdin payload (JSON):
interface HookInput {
  event: string; sessionId: string; cwd: string; timestamp: string;
  toolName?: string; toolCallId?: string;
  tool_input?: unknown;             // PreToolUse
  output?: { text?: string; isError?: boolean; durationMs?: number }; // PostToolUse
  prompt?: string;                  // UserPromptSubmit / Stop context omitted
}
// stdout JSON (optional, exit 0):
interface HookOutput {
  decision?: "allow" | "block";
  reason?: string;
  updatedInput?: unknown;           // PreToolUse only, replaces tool_input (validated by zod again)
  additionalContext?: string;       // appended as system-reminder-style text block
}
```

## Execution Flow (spawn, stdin, exit codes)

1. **Spawn/exec form** — `command` + `args` spawned directly (no shell) where possible;
   shell form (PowerShell `pwsh -c` on Windows) supported for scripts. Windows uses
   `pwsh`/`powershell` per tool shell rule; `.cmd` shims need shell form.
2. **stdin JSON**, closed after write.
3. **Exit codes** (public doc semantics, applied as master prompt §5.1):
   - `0` — success: parse stdout JSON (if any) → decision/mutation/context; empty stdout
     = no decision (normal flow continues).
   - `2` — **hard block**: stderr returned to the model as `tool_result` error text (tool
     events) or prompt rejection reason; tool is NOT executed.
   - other non-zero — non-blocking warning: logged, turn continues.
4. **Matcher** — tool events: match tool name by glob (`Bash|Write` alternation, `*`).
5. **Order** — deny-before-allow resolution not applicable at hook layer; hook output is
   consulted AFTER permission engine and BEFORE execution (PreToolUse pipeline stage).
   Multiple hooks: run in config order, first explicit block wins; `updatedInput` chains
   through subsequent hooks (each reads the latest input).
6. **Timeout** — default 15 s (kill tree), configurable per hook; timeout = non-blocking
   failure (tool continues) except PreToolUse-timeout counts as no-decision.
7. **Env** — hook process gets `HARNESS_PROJECT_DIR` (workspace root), `HARNESS_SESSION_ID`,
   plus stripped env (S4: no provider secrets).
8. **Sandbox** — hooks are commands the *user* configures; they run with user privileges.
   They never change permission decisions to grant themselves (decision limited to
   allow/block of the CURRENT call only).

## Config locations (`settings.json` merge order: user → project → local)

```jsonc
// %USERPROFILE%\.harness\settings.json or <workspace>\.harness\settings(.local)?.json
{ "hooks": [ { "event": "PreToolUse", "matcher": "Bash", "command": "...", "args": [] } ] }
```

## Edge Cases & Failure Modes

- stdout with junk before JSON → find first `{` on… no: strict parse of whole stdout;
  non-JSON stdout with exit 0 = treated as plain-text `additionalContext` (≤4kB) for
  Stop/PostToolUse; for PreToolUse must parse to decision else warning logged.
- Hook crashes (spawn ENOENT) → non-blocking error in tool_result meta (visible in UI).
- updatedInput fails zod validation → block with decisive reason ("hook returned invalid
  mutated input"), tool not executed, model sees error.
- Hook hangs beyond timeout → process-tree kill; `SessionEnd` hook budget capped tight.
- Feedback loops: PostToolUse `additionalContext` is bounded and the same context deduped
  in one turn (hash) to prevent runaway prompt growth.
- Async/background hooks NOT in scope for v1 (documented as future).

## Authorized Sources

- Public hooks reference (code.claude.com/docs/en/hooks, fetched 2026-10-25; exit-code 0/2 semantics, exec/shell form, matcher behavior) — allowed public source.
- Master prompt §7.4 hook runner requirements (design).
