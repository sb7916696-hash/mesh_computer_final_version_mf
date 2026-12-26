# Spec 1 — Agent Loop

Status: draft (Phase 1) | Master prompt: §5/§7.1 | Owner: `packages/harness/src/loop/`

## Purpose

Drive one *turn* of the agent: assemble context, stream from a provider, validate and
execute tool calls in safe batches, and loop until the model stops calling tools, a
guard trips, the user aborts, or a mode gate (plan approval/AskUser) suspends the turn.
The loop is provider-neutral and HTTP-free; the server and CLI both drive it.

## Data Shapes (TypeScript/Zod)

```ts
// messages.ts — canonical, provider-neutral blocks (persisted in SQLite)
type Block =
  | { kind: "text"; text: string }
  | { kind: "thinking"; text: string; signature?: string }   // redacted if unverifiable
  | { kind: "image"; mediaType: "image/png"|"image/jpeg"|"image/webp"; data64: string } // base64
  | { kind: "tool_use"; toolUseId: string; toolName: string; input: unknown }
  | { kind: "tool_result"; toolUseId: string;
      content: Array<{ kind:"text"; text:string }|{ kind:"image"; ... }>;
      isError?: boolean; meta?: Record<string, unknown> };

// HarnessRuntimeEvent — emitted to SSE/tool layers during a turn
// turn.started | thinking.delta | message.delta | tool_call.started |
// tool_call.delta | tool_call.ready | usage.updated
// (server layer re-emits as SSE events; see spec 14 api.md)
type ToolCallState = "created"|"ready"|"permission-ask"|"running"|"done"|"cancelled"|"failed";

interface TurnConfig {
  maxTurns: number;             // default 50
  budgetTokens: number;         // 0.80 * model.contextWindow; see spec 9
  parallelReads: number;        // default 6
  loopGuardLimit: number;       // default 3 identical failing calls
}
```

## State Machine / Execution Flow

```
turn.state: idle → assembling → streaming → executing ⟲ streaming → done
                │              │             │
                │              │             └─ suspension (permission-ask / question / plan)
                │              └─ aborted (AbortController) → finalize-with-holes
                └─ error → turn.error
```

1. **assemble** — build turn context (spec 10): original module system prompt + active
   mode instructions + Memory Files + skill catalog headers + env metadata (OS, shell,
   workspace root, git branch/status snapshot, date) + conversation + tool schemas
   (filtered for current mode/subagent).
2. **budget check** — estimated tokens ≥ 0.80×contextWindow → fire `PreCompact`, compact
   (spec 9), continue.
3. **stream** — `ProviderAdapter.stream(req, ctx, signal)`. Partial events forwarded;
   deltas emitted. Assemble complete `tool_use` blocks from streamed input deltas;
   emit `tool_call.ready` when input JSON parses.
4. **validate** — zod-parse each tool input; malformed → structured `tool_result` with
   `isError: true` + field errors, back to the model for self-correction (no throw).
5. **batch & order** — partition consecutive assistant tool calls into batches:
   consecutive read-only calls (`isReadOnly: true`) run concurrently up to
   `parallelReads: 6`; any mutating tool strictly sequences (batch ends before it).
   Within a batch, results append in tool-call order.
6. **per-call pipeline** —
   `permission check (spec 3)` → `PreToolUse hooks (spec 4; may deny/mutate)` →
   `checkpoint snapshot if tool declares mutated paths (spec 11)` →
   `execute (per-tool AbortSignal + timeout)` →
   `truncate/spill oversized output (>30,000 chars or >2,000 lines → session spill store + line-range hint)` →
   `PostToolUse hooks (may append diagnostics)`.
   AskUser / ExitPlanMode / permission-suspension ⇒ turn suspends; event loop parked;
   resolves via REST endpoints; turn resumes.
7. **loop unrolling** — fetch results into `tool_result` blocks; if the assistant turn is
   then complete and no requests, append the user turn's stop; else stream next model
   call. **Guard rails stop going further when STOP no tool calls** (turn.complete with
   usage totals) — **maxTurns** (50) reached → final message + exit `turn.completed`
   with `stopReason: "max_turns"`; **loop-guard**: 3 *identical consecutive failing*
   tool calls → stopReason `"loop_guard"` + explanatory message; AbortController →
   stopReason `"cancelled"`.
8. **clean cancellation** — abort in-flight stream; kill spawned process trees
   (`taskkill /T /F` equivalent via child pid on Windows); write synthetic
   cancelled `tool_result` blocks for every in-flight/queued `tool_use` ID
   (**invariant: history NEVER contains a dangling `tool_use` without `tool_result`** or
   provider APIs reject the next request); fire `Stop` hook.

## Edge Cases & Failure Modes

| Case | Behavior |
|---|---|
| Provider stream dies mid-`tool_use` JSON | Reconstruct truncated input; if unrecoverable, synthesize `tool_result` error for that ID ("provider ended response mid tool call") and continue turn with clean history. |
| Tool throws unexpectedly | `tool_result` `isError:true`, capture `[stack head ≤ 2000 chars]`; PostToolUseFailure hook path (PostToolUseFailure) gets payload. |
| Repeated failing call (loop-guard) | Track `(toolName, stableJSON(input), isError)` triples; N=3 consecutive identical failures → hard stop with diagnostic text to model. |
| User aborts before permission resolves | Permission promise dropped (request marked stale); turn aborted; no partial execution happens post-abort (check signal at each pipeline stage). |
| Suspension (permission) while *other* batch entries running | Read-only batch continues; the ask tool's result slot stays pending until resolution; mutating queuebacks wait behind it. |
| `thinking` blocks from provider not resalable (e.g. signature stripped by design) | Store but do NOT echo provider-encrypted content of another provider mid-session; adapter layer neutralizes (see spec 13). |
| Model emits recycled `toolUseId` | Detect collision within turn; reject with error block; never overwrite prior result. |
| Event ejection from hooks decide deny | `tool_result` isError with hook reason; PostToolUseFailure. |

## Failure: history-vs-persisted drift
Persist blocks AFTER execution stage; on crash mid-write, next load reconciles by
toolUseId (orphan `tool_use` injection-free rule).

## Authorized Sources

- Public Agent SDK docs (SDK assistant loop, `--output-format stream-json` life cycle), observed black-box behavior of harness CLI flags (`--output-format`/`--include-partial-messages`; see docs/spec/cli-observation.md).
- Anthropic Messages API spec & OpenAI streaming semantics for block lift cue mid-turn.
- Master prompt §7.1 requirements (this design doc), NOT any proprietary bundle content.
