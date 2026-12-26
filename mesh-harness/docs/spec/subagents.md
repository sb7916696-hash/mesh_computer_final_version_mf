# Spec 5 — Subagents (Task tool)

Status: draft (Phase 1) | Master prompt: §5/§7.4 | Owner: `packages/harness/src/subagents/`

## Purpose

Give the model self-delegation: `Task` spawns an isolated child agent with its own
message history, restricted toolset, and turn budget; nested runtime events surface to
the UI tagged by `parentToolCallId`; only a concise report returns to the parent context.
Depth-limited to prevent runaway recursion.

## Data Shapes

```ts
const AgentDefinition = z.object({
  name: z.string(),                    // kebab-case id, unique
  description: z.string(),             // advertised to the parent model via Task
  tools: z.array(z.string()).optional(),// default: built-in allowlist for declared agent
  model: z.string().optional(),        // override provider/model; else inherit parent
  maxTurns: z.number().default(25),    // sub-loop cap (<= parent budget)
  systemPromptAddendum: z.string().optional(),
});
interface TaskInput { subagentType: string; description: string; prompt: string; model?: string; }
```

## Built-in agents (required set)

| id | tools | use |
|---|---|---|
| `general-purpose` | full suite | multi-step research + edits, fresh context |
| `explore` | `Read`, `Glob`, `Grep` | fast read-only codebase search (parallel-friendly) |
| `plan` | `Read`, `Glob`, `Grep` | architectural planning, read-only |

Defined in code (`builtins.ts`); never writable from disk.

## Custom agents

Scanned from `%USERPROFILE%\.harness\agents\*.md` and `<workspace>\.harness\agents\*.md`
(+ `.claude\agents\` read-compatibility). YAML frontmatter: `name`, `description`,
`tools`, `model`, `maxTurns`; body = instructions prepended to the subagent system pass.

## Execution flow

1. Parent (assistant) emits `tool_use { Task, input }` — validated.
2. Registry resolves agent id (built-in first, then user/project files; later sources override).
3. Child runtime created: fresh message history = [child system prompt (agent body), user message = Task.prompt]; toolset = agent.tools ∩ parent toolset; **depth = parent.depth + 1**; refusal at depth > `maxDepth: 2`.
4. Child runs the SAME agent loop (spec 1) with sub-config (maxTurns child budget).
5. Each child `HarnessRuntimeEvent` wrapped as `subagent.event` `{ parentToolCallId, childEvent }` — server re-emits nested SSE for live UI (spec 14).
6. On child completion, only the final assistant text (≤ 8,000 chars, hard truncate) is
   returned to the parent as `tool_result` (`meta: { subagent: id, turnsUsed, aborted? }`).
   Child message history is NOT merged into parent history (context isolation).
7. Aborting parent turn aborts child (AbortSignal chain).

## Edge Cases & Failure Modes

- Unknown `subagentType` → structured error result listing available agents.
- Custom agent shadowing a built-in name → user file wins? **No**: built-ins win (predictable), warning logged.
- Child loops to maxTurns → returns "stopped at maxTurns" summary + partial findings.
- Child permission suspension: UI resolves in the SAME pending-permission UI (parentToolCallId decoration; approval applies to child call with same mode rules).
- Read-only agent (explore) attempting Write → tool absent so model gets "unknown tool" — instead: registry rejects with explicit error result ("tool not available to this agent").
- Deep Task→Task→Task (depth 2 allowed, depth 3 refused) returns suggestion to do work inline.
- Cost/usage of child turns accumulated into parent session usage (spec 11).

## Authorized Sources

- Public claude-docs pages (subagents & the `--agents` CLI flag observed black-box: agent JSON `{description, prompt}` shape) — docs/spec/cli-observation.md.
- Master prompt §7.4 requirements (design).
