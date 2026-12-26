# Spec 3 — Permissions Engine

Status: draft (Phase 1) | Master prompt: §5/§7.3 | Owner: `packages/harness/src/permissions/`

## Purpose

Decide allow/deny/ask for every tool call from: rules (`Tool(specifier)` grammar), the
active mode, the workspace path guard, and built-in sensitive-file deny rules; suspend
mutating calls awaiting interactive resolution; persist session/project approvals.

## Data Shapes (TypeScript/Zod)

```ts
const Rule = z.object({
  toolPattern: z.string(),   // ToolName or ToolName(specifier); mcp__server__* glob
  effect: z.enum(["allow", "ask", "deny"]),
  source: z.enum(["builtin", "user", "project", "local", "session"]), // precedence storage
});
const Mode = z.enum(["default", "acceptEdits", "plan", "bypass"]);
// decisions the caller can take on an "ask"
const Decision = z.enum(["allow_once", "allow_session", "allow_project", "deny"]);

interface PermissionRequest {
  requestId: string; sessionId: string; toolCallId: string;
  toolName: string; input: unknown;
  diffPreview?: string;
  reason: string;                 // why ask (e.g. "matches mode default: mutating tool")
  suggestedRule: string;          // e.g. "Edit(src/**)" — pre-anchored for allow_project
}
interface PermissionResolution { requestId: string; decision: Decision;
  updatedInput?: unknown; feedback?: string; }
```

## Rule grammar (parse + match)

- `ToolName` — all invocations of the tool.
- `ToolName(specifier)` — specifier matched against tool-specific projection:
  - `Bash(subcommand-pattern)`: shell-style prefix/fnmatch patterns against the command
    and each subcommand (`git *`, `npm test:*` prefix semantics: "starts with").
  - `Edit(path-glob)`, `Read(path-glob)`, `Write`, `MultiEdit`, `NotebookEdit`: glob
    against target path (`src/**` w.r.t. workspace root; `**/src/**` any depth).
  - `WebFetch(domain:host)` / `WebFetch(domain:wildcard.tld)`: hostname rules.
  - `mcp__server__tool` / `mcp__server__*`: sanitized names (spec 8).
- Parsing failure → rule ignored + startup warning (never crash).

## Execution Flow — evaluation order (all rules, then mode) — documented pipeline

```
1. deny rules (any source)             → deny
2. ask rules                           → ask
3. allow rules                         → allow
4. workspace path guard (spec below)   → block/ask
5. active mode default                 → tool.defaultPermission adjusted by mode
```

### Mode defaults

| Mode | Read tools | Write/Edit/MultiEdit/Notebook | Bash | WebFetch/WebSearch | MCP tools |
|---|---|---|---|---|---|
| `default` | allow (in-jail) | ask | ask | ask | ask unless rule |
| `acceptEdits` | allow | allow (in-jail) | ask | ask | ask unless rule |
| `plan` | allow | **deny** | deny (allowlisted read-only list only) | ask | ask if read-only-ish else deny |
| `bypass` | allow | allow | allow | allow | allow (persistent red UI banner; explicit opt-in) |

### Built-in deny rules (always first)

`.env`, `.env.*` except `.env.example`, `**/*.pem`, `**/*.key`, `id_rsa`, id_ed25519,
`%APPDATA%\HarnessStudio\vault.enc`. Apply to Read/Bash-output redirections best-effort;
path tools strictly.

## Workspace path guard (`path-guard.ts`)

- Workspace roots: primary cwd + `--add-dir`-style session additions.
- Every tool path arg resolves via `fs.realpath` (symlink/junction collapse).
- Outside-established-root target → treatment: `Read`/mutating = unless user approved for
  this path prefix during this session (prompt shows absolute path; session-scoped).
  UNC (`\\server\share`) & other-drive escapes behave identically (S5).
- `../..` traversal that resolves inside → allowed; the *resolution* is what counts.

## Interactive flow (server & CLI shared shapes)

1. Engine returns `{ type: "ask", request: PermissionRequest }` → turn suspension (loop
   promises). 2. User resolves once (allow_once / allow_session / allow_project / deny +
   optional feedback). 3. `allow_project` persists `suggestedRule` into
   `<workspace>\.harness\settings.local.json` (gitignored). 4. Engine re-evaluates with
   `updatedInput` if provided. 5. `deny` returns structured tool_result to model
   ("Permission denied by user. Feedback: …") — the model may change strategy, may NOT
   retry the identical denied call (loop-guard also triggers).

## Edge Cases & Failure Modes

- Rule file invalid JSON / malformed pattern → skipped with warning; never blocks all.
- deny rule vs allow rule same priority: deny wins (explicit eval order).
- Two ask rules and an allow rule for same call → allow rules rank below ask: ask.
- `bypass` requires explicit CLI flag or UI confirmation every session; project
  `settings.json` alone silently enabling bypass is refused (S9).
- Permission request races (two asks in one batch): serialize ID-wise; resolution order
  independent; each completes its own tool in requeued order (mutating queue).
- `allow_session` map is per sessionId; resuming a forked session carries rules with it.
- webfetch domain allow/deny merge with rule grammar; deny-most-specific wins.
- Loop-guard + repeated user-denied identical call: denial feedback returned once, then
  stopReason loop_guard.

## Authorized Sources

- Public claude-code permission docs (rule grammar, mode list observed black-box in CLI `--help`: `--permission-mode acceptEdits|auto|bypassPermissions|manual|dontAsk|plan`, allowed/disallowed tools flags) — captured in docs/spec/cli-observation.md.
- Master prompt §7.3 (this design).

## Open defaults (flagged)
- `auto`/`manual`/`dontAsk` flags we expose as `default`/`plan` equivalents? — **decision**: ship 4 modes named per master prompt; map `dontAsk`→`default`. Documented in providers/config spec.
