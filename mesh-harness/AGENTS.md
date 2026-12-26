# AGENTS.md — THE-VEL

Project context for AI sessions in this workspace. Loaded automatically by the
harness at session start (see `packages/harness/src/context/memory-files.ts`).

## What this repo is

THE-VEL is a local, provider-neutral coding-agent harness:

- `packages/harness` — agent loop, tools, skills, subagents, plugins, MCP client, CLI (`thevel`)
- `packages/providers` — provider adapters + model catalog (`src/models.json`)
- `packages/server` — Fastify HTTP/SSE API and session manager
- `packages/web` — React UI (Vite)
- `packages/shared` — zod DTOs shared across server/web
- `.harness/settings.json` — project settings: custom providers + MCP servers
- `.harness/skills/` — installed skill packs (nested bundle layout)
- `.opencode/opencode.json` — OpenCode-format provider + MCP config (source of truth
  when porting providers from OpenCode); `.opencode/skills` is a directory junction
  to `.harness/skills` so both tools see the same packs

## Providers

Native adapters (compiled in): `anthropic`, `openai`, `gemini`, `openrouter`,
`zai`, `ollama`, plus `openai-compat` for custom gateways.

Custom OpenAI-compatible gateways are declared in `.harness/settings.json`
(`customProviders`): google, deepseek, groq, xai, moonshot, minimax, cerebras,
nvidia, lmstudio, llama.cpp, opencode-zen.

Rules:

- **Never** store API keys in files. Keys live in the vault under the key id
  `provider:<id>` (e.g. `provider:deepseek`). Plaintext secrets are rejected by
  the MCP/settings validators.
- A provider is live once its key exists in the vault: `GET /api/providers`
  imports the real model list from `{baseUrl}/models` (5-minute cache) instead of
  the bundled catalog.
- Models priced at `0` (prompt + completion) or flagged `free: true` are named
  `"<model name> (free)"` by the adapters, and the UI picker shows that label.
- `models.json` holds only Anthropic's models, so a new user has real ones to pick from.
  Every other provider lists nothing until its key is added. Never add fake or example
  models or data to the app.

To add a provider or connector for everyone, add it to `packages/providers/src/directory.ts`
or `packages/harness/src/mcp/directory.ts`, then run `npm run check:directory`. Never list
one you haven't seen answer.

## MCP servers

Configured in `.harness/settings.json` → `mcpServers`: playwright,
chrome-devtools, github, sequential-thinking, memory (stdio) and postman,
supabase (streamable-http). Secrets use `${secret:KEY}` references resolved at
connect time. The OpenCode manifest in `.opencode/opencode.json` mirrors the
upstream set (windows-mcp, desktop-testing, netlify, StitchMCP, lovable,
firebase, docker, reverse-engineering).

## Skills

`.harness/skills/` holds the imported OpenCode bundles (~560 skills across 15
packs such as `aiee-skills`, `anthropic-skills`, `secondsky-skills`,
`ui-ux-pro-max`). Discovery is recursive (`<pack>/skills/<name>/SKILL.md`).

The system-prompt catalog collapses nested bundles into `<skill-pack>` rows, so
the catalog costs ~1k tokens instead of ~37k. Call `Skill` with
`id="<pack>/*"` to list a pack, then call it again with the exact id to load the
body. Loose (top-level) skills are advertised individually.

## Context limits (Claude Code defaults)

- Default working window: **128,000 tokens**; maximum supported: **200,000**.
- Compaction triggers at 80% of the selected model's `contextWindow`
  (`checkBudget`, `packages/harness/src/context/budget.ts`); a `contextWindow`
  of `0` disables the check, so every profile must declare a real window.
- Per-request tool-result text is truncated at 30,000 chars
  (`truncateToolResultsForRequest`), skill bodies at 50,000 chars.
- Prefer reading targeted ranges over whole large files; avoid dumping
  `node_modules`, `dist`, or `.harness/skills/**` assets into context.

## Commands

```
npm run build          # all workspaces
npm test               # harness + providers + server suites
npm run test:e2e       # real browser through the UI
npm run lint           # ESLint; keep it at zero problems
npm start              # server + UI on http://127.0.0.1:4747
npx thevel doctor      # environment/self-check
npx thevel             # interactive CLI in this workspace
```

## Naming

The product name is THE-VEL. These internal names stay as they are, because
changing them would orphan saved keys and sessions or break configs:
the `HarnessStudio` keyring service, `.harness/`, `HARNESS_*` variables, and the
`@harness-studio/*` package scope.

## The global folder

`~/.harness` (`packages/harness/src/global-home.ts`) holds what applies in every folder:
`settings.json` (providers, MCP servers, hooks), `skills/`, `agents/`, `commands/`,
`plugins/`, `output-styles/`, `projects/` (per-project memory) and `data/` (sessions,
checkpoints, key index). Anything added in the app goes here. API keys stay in the OS key
store. A project's `.harness/` only adds to this, once the folder is trusted.

## Workspace trust

`packages/harness/src/permissions/workspace-trust.ts` gates every project setting that
can run commands, redirect keys or loosen approvals: `hooks`, `mcpServers`,
`customProviders`, `permissionMode`, `permissions` and `lspServers`. Check
`trust.isAllowed(root)` before applying a new setting of that kind, and add its key to
`GATED_KEYS`. Writes the user makes through the app go through `trust.editByUser`.

## Clean-room rule

Never decompile, unpack or copy from the proprietary `claude.exe`. Build from public
docs, documented config formats and `--help` output. What is and is not built yet is
listed in `docs/claude-code-compat.md`.

## Conventions

- TypeScript strict, ESM, zod at every boundary; no `any` in public APIs.
- Keep provider-specific wire formats inside `packages/providers/src/adapters/`.
- Tests must keep passing without network access. Their stand-in provider lives in
  `packages/test-support`, which only tests may import; nothing in the app may depend on it.
