# Spec 7 — Slash Commands

Status: draft (Phase 1) | Master prompt: §5/§7.4 | Owner: `packages/harness/src/commands/`

## Purpose

Route `/command [arguments]` typed by the user (CLI composer or web composer): built-ins
execute engine-side; custom markdown commands expand into prompts; MCP prompts surface as
commands. Server exposes the combined catalog for the UI menu (spec 14).

## Data Shapes (TypeScript/Zod)

```ts
const CustomCommand = z.object({ id: z.string(),          // path-derived ("/teams/release")
  description: z.string().optional(), allowedTools: z.array(z.string()).optional(),
  model: z.string().optional(), body: z.string() });       // body = markdown + substitutions
```

## Built-in commands (required)

| Command | Behavior |
|---|---|
| `/help` | list commands; argument hints |
| `/clear` | clear in-memory conversation for the session (new branch; persisted history kept until compaction policy) |
| `/compact [focus]` | manual compaction with focus instructions (spec 9) |
| `/model [provider/model]` | interactive or direct model switch (mid-session, spec 13) |
| `/agents` | list available subagents incl. custom |
| `/permissions` | list current rules/modes; add/remove with input |
| `/mcp` | server health + tool/resource/prompt list |
| `/memory` | open/edit AGENTS.md & imports (spec 10 files) |
| `/todos` | show current todo list |
| `/cost` | session token & cost totals |
| `/resume` | session picker (project-scope list) |
| `/plan` | toggle plan mode; from plan → ExitPlanMode flow |
| `/init` | generate starter `AGENTS.md` (onboarding skill) |
| `/doctor` | run environment checks (spec: tooling/doctor) |
| `/revert [checkpointId]` | 1-click revert to checkpoint (spec 11) |

## Custom commands

Files: `<workspace>\.harness\commands\**\*.md` and
`%USERPROFILE%\.harness\commands\**\*.md` (plus `.claude\commands\**` read-compat).
- id = path-derived (`commands/review.md` → `/review`; nested `teams/release.md` → `/release`).
- Frontmatter: `description`, `allowed-tools` (comma list — tool filter for the turn),
  `model?`.
- Substitutions: `$ARGUMENTS` (whole), `$1`..`$9` (positional), `@path/to/file` inline
  expansion (file contents inlined as quoted block ≤ 50kB each with boundary notice).

## MCP prompts

If an MCP server exposes prompts (`prompts/list`), register `mcp__<server>__<promptName>`
slash commands with argument schemas (spec 8).

## Execution Flow — on `/command` submit

1. Parse `name` + args. 2. Resolve built-in → execute server-side, direct SSE feedback.
3. Else custom → substitute → submit as user message (`meta.slashCommand = id`) so the
   turn is auditable. 4. Unknown → error text in composer (no turn).

## Edge Cases & Failure Modes

- Argument quoting with spaces: split positionals by shell-ish rules; quoted groups.
- `@file` missing → visible error in expansion, no turn.
- Custom command id colliding with built-in → built-in wins (warning on load).
- `allowed-tools` intersection with mode rules (permission engine still applies).
- Deeply nested commands dir orders load id conflicts (later source overwrites).
- /clear semantics: history preserved in DB; runtime context reset; compaction data kept.

## Authorized Sources

- Master prompt §7.4 command list (design requirement).
- Black-box CLI observation (`--help` shows no slash surface; commands are public docs concepts — code.claude.com slash-commands) — allowed public docs; cited in cli-observation.md.
