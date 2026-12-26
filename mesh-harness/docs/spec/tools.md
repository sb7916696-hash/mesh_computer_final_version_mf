# Spec 2 — Built-in Tool Suite

Status: draft (Phase 1) | Master prompt: §5/§7.2 | Owner: `packages/harness/src/tools/`

## Purpose

Define the complete built-in tool surface (14 tools), their zod input schemas, execution
semantics, safety invariants (read-before-write, path jail, output caps), whether each
is read-only, and its default permission class. Custom/MCP tools implement the same
`ToolDefinition` contract.

## Data Shapes (TypeScript/Zod) — ToolDefinition contract

```ts
interface ToolDefinition<I, O> {
  name: string;                       // exact, as the provider sees it
  description: string;                // ORIGINAL prose, written from scratch
  inputSchema: z.ZodType<I>;          // -> draft-07 JSON Schema for providers (spec 13)
  isReadOnly: boolean;                // batching/parallelism + mode gating
  defaultPermission: "allow" | "ask"; // baseline before rules/modes
  mutatePath?(input: I): string[];    // absolute paths the checkpoint layer snapshots
  timeoutMs: number;
  execute(input: I, ctx: ToolContext, signal: AbortSignal): Promise<ToolOutput>;
}
interface ToolContext { cwd: PathGuard; sessionId: string; readFilesMap: AtomicMap<Path,mtime>;
                        spill: SpillStore; todos: TodoStore; services: {...}; }
type ToolOutput = { textKind?: "text"|"markdown"; text: string; images?: Image[]; meta?; diffPreview?: string; };
```

## Tool inventory (14)

| Tool | Input (zod essentials) | Semantics/invariants | R/O | Default |
|---|---|---|---|---|
| `Read` | `path`, `offset?=1`, `limit?=2000` | `1:`-indexed `cat -n` lines; rejects binary (NUL sniff); images → base64 `image` block; records `path+mtime` in `readFilesMap`; path-jail enforced | yes | allow |
| `Write` | `path`, `content` | **refuses if file exists unless previously `Read` in this session AND mtime unchanged**; auto-creates parents; returns unified diff preview | no | ask |
| `Edit` | `path`, `oldString`, `newString`, `replaceAll?=false` | requires prior `Read` + fresh mtime; 0 occurrences → error, >1 without `replaceAll` → error; preserves file CRLF/LF; diff preview | no | ask |
| `MultiEdit` | `path`, `edits[] (each Edit op)` | sequential application **in memory**; all-valid-before-write atomicity; single diff preview | no | ask |
| `NotebookEdit` | `path(.ipynb)`, `cellId?/newCell`, `mode: replace/insert/delete`, `cellType?` | JSON-cell safe edits; never corrupts metadata/outputs | no | ask |
| `Glob` | `pattern`, `path?` | `fast-glob`; respects `.gitignore` by default; skips `.git`/`node_modules`; sort mtime desc; cap 500 results + overflow notice | yes | allow |
| `Grep` | `pattern`, `path?`, `glob?`, `type?`, `outputMode: files_with_matches/content/count`, `-i?`, `-A/-B/-C?` | spawns bundled `rg --json` (spec: tooling `@vscode/ripgrep`); streams results; caps file list/memory | yes | allow |
| `Bash` | `command`, `timeout?=120_000(max 600_000)`, `runInBackground?=false`, plus phase-2 helper tools `BashOutput(shellId)`, `KillShell(shellId)` | spawn `pwsh.exe`/`cmd.exe` (win) or `bash`/`zsh`; tracked cwd; output ring buffer; process-tree kill on abort/timeout; pager suppression (`GIT_PAGER=cat`, `CI=1`); **secret-env stripping (S4)** | no | ask |
| `WebFetch` | `url`, `prompt` | fetch (5 MB cap, 30 s timeout), HTML→markdown boilerplate strip, SSRF private-IP block (spec 15 S8), domain rule check | yes | ask |
| `WebSearch` | `query`, `allowedDomains?`, `blockedDomains?` | pluggable adapter (DuckDuckGo-lite/Brave/Tavily/SearXNG), off by default | yes | ask |
| `TodoWrite` | `todos[] {id, content, status pending|in_progress|completed, priority}` | replaces list; ≥1 `in_progress` warning (invariant); **emits `todos.updated` (SSE) on every invocation**; SQLite-backed | session-state | allow |
| `Task` | `subagentType`, `description`, `prompt`, `model?` | spawn subagent (spec 5); stream nested events tagged `parentToolCallId`; return concise report only | dynamic | allow |
| `Skill` | `id` | load full `SKILL.md` body + base dir & ≤10 resource file list (spec 6) | yes | allow |
| `AskUser` | `questions[] {question, header, options?[{label,description}], multiple?}` | suspend turn; UI card; answers return as tool_result (spec 14 endpoints) | yes | allow |
| `ExitPlanMode` | `plan` (markdown) | plan-mode only; submits plan for approval flow (spec 12) | yes | ask |

*Naming remark: model-visible tools are exactly this set; sub-tasks (BashOutput/KillShell) are phase-3 helpers registered in the same registry.*

## Execution Flow — invariant details (drive acceptance tests - spec: parity suite 2,3)

1. **Read-before-write**: `Write`/`Edit`(nonexistent-file) fail unless target was Read
   this session; error text tells the model to `Read` first (self-correction).
2. **Stale-mtime guard**: store `fsStat.mtimeMs` at Read; at Write/Edit compare; external
   change → reject with "file changed since read; re-Read".
3. **Path jail (spec 3 path-guard)**: resolve `fs.realpath` on every path argument;
   escape attempt → blocked or explicit user approval (approval session-scoped).
4. **Output caps**: single tool output >30,000 chars or >2,000 lines → spill file +
   `meta.spilledTo{path, totalLines, lineRangeHint}` in `tool_result` text.
5. **Deterministic errors**: all rejections are returned as structured `tool_result`
   (never thrown into the loop); the model self-corrects.

## Edge Cases & Failure Modes

- Symlink swap between Read and Write (TOCTOU): realpath check immediately pre-write.
- Path is a directory → typed error (`EISDIR`), not crash.
- `Edit` on CRLF file with LF `oldString`: normalize compare; preserve original EOLs.
- `Grep` on huge repos: hard caps; `--max-count`; `files_with_matches` default cap ≤ 1000.
- Bash SIGTERM ordering: kill children first, then shell; orphan detection via pid tree.
- NotebookEdit corrupted JSON returns parse error with offsets; no partial write.
- Glob patterns with `**` + absolute base outside jail → clamp to cwd Jail.
- Skill id unknown → structured "unknown skill" result (model retries).

## Authorized Sources

- Public Anthropic tool-use docs (tool_use/tool_result schema), OpenAI function-calling docs: block shapes.
- Black-box observation of the documented claude CLI surface (`--help` output captured in docs/spec/cli-observation.md): Read offset/limit format, Edit invariant expectations.
- Master prompt §7.2 table (requirements, this project), no proprietary bundle content.
