# Spec 9 — Context Budget & Compaction

Status: draft (Phase 1) | Master prompt: §5/§7.1 (budget), §10.1 /compact | Owner: `packages/harness/src/context/`

## Purpose

Keep the conversation inside the model's context window: estimate tokens, warn at 80%,
auto-compact with an original prompt, spill oversized tool outputs, and preserve durable
state (todos, goals, open threads) across compaction.

## Data Shapes

```ts
interface ContextBudget { modelWindow: number; safeThreshold: 0.80; estimateTokens(req): number }
interface CompactionResult { summaryText: string; preservedTodoIds: string[];
  droppedFrom: number; droppedTo: number; usageBefore: number; usageAfter: number }
```

Token estimation (v1, deterministic & offline): chars/4 per text block + fixed per-block
overhead + tool-schema footprint counted once per session (documented approximation;
user can override `contextWindow` per model in config).

## Flow

1. Every model call: budget = estimate(messages) + max of (provider completion cap).
   `estimate ≥ 0.80 × window` → compaction (auto) BEFORE streaming.
2. **PreCompact hook** (matcher: `manual|auto`) fires; its `additionalContext` is inserted
   into the summarizer prompt; hook cannot block (context injector only).
3. **Summarizer**: a single LLM call using `prompts/compaction-prompt.ts` (ORIGINAL text)
   with instructions to produce: goal restatement, key technical decisions, current task list,
   open files/tool state, next steps — sections defined in our prompt. Uses the same
   provider unless a cheaper compaction model configured per session.
4. New history = [summary as system-role style message], then recent N messages that fit
   (N chosen so post-estimate ≤ 0.60 × window floor — headroom for the next turn),
   preserved `tool_result` coherence: never begin the retained window with a dangling
   `tool_result` w/o its `tool_use` or vice versa (trim back to a clean boundary).
5. Checkpoint: pre-compaction full history is retained in SQLite unchanged; compaction
   is a **logical view** (pointer `historyCompactedUpTo`), so `/revert`-style undo of a
   compaction is possible; checkpoint.created event fires (audit).
6. Manual compaction: `/compact [focus]` — focus string appended to summarizer prompt.

## Spill store (tool outputs)

`Bash`/`Read`/Grep etc. oversized outputs (>30,000 chars or >2,000 lines) BEFORE they hit
history: full text Written to `%APPDATA%\HarnessStudio\spill\<sessionId>\<toolCallId>.txt`;
history keeps head+tail excerpt + `[SPILLED: 4,812 lines at <path>: type Read offset=1000 limit=200]`
line-range hint so the model can Read the spill file (path validated inside app data,
read tool special-jails allowlist for spill dir).

## Edge Cases & Failure Modes

- Summarizer call fails/aborts → retry once; failure → turn continues with warning +
  `context.usage.pct` ≥ threshold warnings on composer meter (manual user action).
- Model without tool-calling for summary → provider `text`-only path using same messages.
- Tiny context windows (<32k): compaction threshold floor at 8k tokens effective history.
- User mid-turn compaction triggered only at turn boundaries (queued).
- Tool-schema token count changes when tools added/removed (MCP connect) → recompute.
- Duplicate summaries (compact → compact) → summary-of-summary with cumulative goal list.
- Post-compact: `getSessionContextInspector` API reports before/after token histogram.

## Authorized Sources

- Public tokenization/estimation常识 (chars-per-token heuristics documented widely; exact counts come from provider usage endpoints — usage.updated event carries real counts).
- Master prompt §7.1 budget trigger + §10.1 /compact (design).
