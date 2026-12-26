docs/progress.md
================

## Phase 0 — Audit + repo scaffold (2026-10-23)

**Changed**
- Deleted prototype artifacts per master prompt: `rea-harness-app\`, `harness-*.png`,
  `.playwright-mcp\`, and `%TEMP%\opencode\` extraction leftovers. MCP configs and the
  `@anthropic-ai/claude-code` reference untouched (details: `docs/audit.md`).
- Scaffolded `harness-studio\` npm workspace: `packages/{shared,providers,harness,server,web}`,
  `docs/` (audit, tooling, spec index, progress), `scripts/doctor.mjs`,
  `tsconfig.base.json` (strict, NodeNext), `.gitignore` (env/keys/db excluded),
  `README.md`, `THIRD_PARTY_NOTICES.md` skeleton.
- Tooling decided: npm workspaces (pnpm absent), TypeScript 5.9 strict, React 18 +
  Vite 6 + Tailwind 4 for the UI scaffold, Zod 4 for shared schemas.

## Phase 0 — Tooling gate completed (2026-10-25)

**Changed**
- Installed + approved (npm 11 `allowScripts`) in `harness-studio` root devDeps:
  `@vscode/ripgrep` (bundled `rg.exe` 15.0.0), `@ast-grep/cli` 0.51.0,
  `playwright` + Chromium 156.0.8078.4, `@modelcontextprotocol/sdk` +
  `@modelcontextprotocol/inspector`, `better-sqlite3` 13.0.3, `@napi-rs/keyring`,
  `@types/better-sqlite3`.
- Rewrote `scripts/doctor.mjs` → real Phase 0 gate probe: node, shared constants,
  ripgrep, ast-grep, playwright chromium, MCP SDK, SQLite RW, keyring (Windows
  Credential Manager roundtrip), port 4747, REA toolkit.
- Updated `docs/tooling.md` and `docs/audit.md` addendum (VS C++ toolchain absent
  → native modules must use prebuilt bindings).

**Verified — Phase 0 acceptance gate**
- `npm run build` passes (all 5 workspaces emit).
- `npm run doctor`: 11/11 checks ok (incl. SQLite RW, Credential Manager keyring
  roundtrip, chromium present, rg 15.0.0, ast-grep 0.51.0, REA 6.7.0).

**Environment constraints carried forward**
- No Visual Studio C++ toolchain: never add native deps that need source builds;
  `better-sqlite3`'s packaged prebuilds are proven working.
- npm 11 `install-scripts` gating: `esbuild`/`@ast-grep/cli`/`better-sqlite3`/
  `@modelcontextprotocol/inspector` scripts approved at repo level; after a fresh
  clone the approvals must be re-run (`npm install-scripts approve <pkg>`).
- No live LLM credits (OpenRouter key 402) → offline/mock provider fixtures for tests.

**Left for later phases**
- All implementation (Phase 1 starts with the 15 specs in `docs/spec/`).
- Playwright/playwright-core available but unused until Phase 7 e2e.
- ripgrep bundling done; SQLite store wiring Phase 4; MCP client Phase 5;
  Fastify Phase 6; real UI Phase 7; security gate Phase 8; packaging/docs Phase 9.

**Open decisions flagged to user (defaults chosen, see docs/audit.md)**
1. WebSearch backend — pluggable/off by default until user picks one.
2. npm vs pnpm — npm (pnpm not installed).
3. Key validation strategy — `GET /v1/models` where possible, else 1-token call;
   catalog fetched on successful validation, free/paid labeled (OpenRouter pricing
   native; curated tiers + "unknown" elsewhere).

## Phase 1 — Behavioral analysis + clean-room specs (2026-10-25)

**Changed**
- Wrote all 16 spec files + 1 reference doc in `docs/spec/`: agent-loop, tools,
  permissions, hooks, subagents, skills, slash-commands, mcp, context-compaction,
  memory-files, sessions, plan-mode, providers, api, security, opencode-ui,
  plus `cli-observation.md` (black-box `claude --help` evidence cited by other specs).
- `docs/spec/index.md` extended: 16 specs (master's 14 + security/api split + opencode-ui),
  section mappings corrected to the real master-prompt numbering (§5–§13).
- `THIRD_PARTY_NOTICES.md` filled: OpenCode MIT attribution (analysis-only clone at
  `_ext/opencode`), MCP SDK, keyring, Phase 0 tooling licenses.
- Phase-1 QA incident fixed: three corrupted writes (a garbled Unsplash-notice file, a
  bogus `resize.md`, corrupted `plan-mode.md`) were deleted/replaced with real specs;
  root cause = writing specs from summarized context instead of verified sources.
  Correction rule going forward: never write a spec file from memory of a summary —
  read the target + master-prompt section first. `providers.md` verified coherent and
  aligned to master §8 contract (adapters, listModels/testConnection, catalog strategy).

**Verified**
- Spec set check: exactly the master §5 list (14) + 3 documented extras,
  all containing required sections (Purpose / Data Shapes / Flow / Edge Cases /
  Authorized Sources).
- Cross-references consistent: tools.md→spec 12 (plan approval), subagents→cli-observation,
  permissions→cli-observation, sessions→api/spec 14, security→S1–S12 test mapping.

**Left for Phase 2**
- `packages/providers`: adapters (anthropic, openai, gemini, openrouter, zai, ollama,
  openai-compat, mock), `normalize-tools.ts`, `json-tool-fallback.ts`,
  `scripts/mock-llm-server.ts`; Vitest with mock/error fixtures (no live credits).

## Phase 2 — `packages/providers` (2026-10-25)

**Changed**
- `packages/shared`: added `src/messages.ts` — canonical, provider-neutral block
  schemas (Text / Thinking / Image / ToolUse / ToolResult, `MessageSchema`) in
  zod 4; re-exported from `shared/index.ts`. Nothing provider-specific is ever
  persisted (spec 13 / master §8.1).
- `packages/providers` (depends on `@harness-studio/shared` + zod 4):
  - `types.ts` — ProviderId union (8 adapters), ModelInfo + validated schema
    (with `source` defaulting to `catalog`), ProviderAuthContext (vault-at-call
    time, never cached), ToolSchema, HarnessModelRequest, ProviderEvent,
    FinishReason, error kinds + status/body classification + Retry-After
    parsing, ProviderRequestError, ProviderAdapter contract.
  - `sse.ts` — tolerant SSE reader (comments, multiline data, CRLF, split
    chunks), NDJSON reader (ollama), `expectOk` status→mapped-error guard,
    `probeOpenAIStyle` cheap authenticated probe.
  - `normalize-tools.ts` — zod→draft-07 (zod 4 builtin `z.toJSONSchema`) and
    provider shaping (openai/anthropic/gemini stripping `$schema`,
    `additionalProperties`, `$ref`), non-object root wrapping.
  - `json-tool-fallback.ts` — ORIGINAL extraction protocol for tool-less
    models (fenced json blocks, unknown-name rejection, one structured repair
    prompt) + `buildToolExtractionSystemPrompt` / `buildRepairPrompt`.
  - `registry.ts` — ProviderRegistry, static catalog via
    `import models.json with { type: "json" }` (validated, unknown ids warned
    not fatal), per-provider filtering, config overrides (patch + insert,
    `source: "config"`), `provider:<id>` vault key convention.
  - Adapters: `openai-style.ts` (shared OpenAI-wire streaming core: tool-call
    delta accumulation per index, usage chunk handling, error classification,
    single finish-aborted on abort), plus `openai`, `openrouter` (dynamic
    catalog sync with pricing ×1e6, static fallback), `zai` (GLM coding base,
    reasoning_content→thinking, empty-body auth probe, stream_options
    stripped), `openai-compat` (per-profile baseUrl/headers/vault key,
    capabilities from profile config), `anthropic` (SSE, cache_control system,
    thinking/signature deltas, tool id/name from content_block_start,
    message_start/delta usage), `gemini` (streamGenerateContent alt=sse,
    functionDeclarations, synthesized `gemini_call_<n>` ids with bounded
    nameByCallId map, thought parts, MAX_TOKENS→length), `ollama`
    (/api/tags discovery with static fallback, NDJSON, `think:true` opt-in,
    raw function defs), `mock` (scripted MockStep engine, abort/abandon/error
    steps, request recording). Barrel `index.ts` exports everything +
    `createDefaultRegistry()` (openai-compat instantiated per profile).
- `packages/providers/build-copy.mjs` copies `src/models.json` → `dist/`
  (tsc emits no assets) — wired into the build script.
- `scripts/mock-llm-server.mjs` — OpenAI-wire fixture server (text / tool with
  fragmented arguments / reasoning_content scenarios, 429+Retry-After, 401,
  GET /v1/models) importable in-process or standalone-run (import guard).
- Root `package.json`: added `test` script; build script now builds `shared`
  then `providers` before the workspace pass (npm runs workspaces
  alphabetically, not topologically — providers type-checked against a stale
  shared dist otherwise).
- Vitest: `vitest.config.ts` + 8 test files under `packages/providers/tests/`
  (normalize-tools, json-tool-fallback, error mapping, SSE/NDJSON, catalog,
  mock adapter incl. abort semantics, openai-style kernel against the fixture
  server, anthropic via stubbed fetch + SSE fixture).

**Verified — Phase 2 acceptance gate**
- `npm run build` exit 0 (all workspaces, shared before providers; models.json
  copied into dist).
- `npm test` exit 0: 8/8 files, 58/58 tests (incl. tool-call id/name tracking
  fix and single-finish abort semantics).
- `npm run doctor`: 11/11 ok.
- Clean-room: all provider logic written from public API docs + original
  compilation for `models.json`; no code from `_ext/opencode` or
  `@anthropic-ai/claude-code`.

**Left for Phase 3**
- `packages/harness` engine per master §7.1 (agent loop over these adapters:
  block reconstruction, tool dispatch, ret/backoff policy ownership, JSON
  fallback wrapper integration, compaction hooks).
- streaming parity: gemini/ollama/openrouter adapters have no per-adapter
  fixture tests yet (openai-style kernel + anthropic covered); add fixtures in
  the Phase 12 parity suite or as incidents surface.

## Phase 3 - `packages/harness` agent loop (2026-10-26)

**Delivered — harness engine per spec 3 (`docs/spec/agent-loop.md`), implemented
against master §3/§6/§7.1**

- `packages/harness` structure: `loop/` (agent-loop.ts with StreamAssembler,
  turn-executor.ts with batch/error/duplicate-id/hook pipeline, cancellation.ts,
  loop-guard.ts, runtime-events.ts), `tools/` (registry, paths, Read/Write/Edit/
  Glob/Grep/Bash/Index/DirectoryList), `prompts/system-prompt.ts` (original
  clean-room prompt), `context/budget.ts`, `cli.ts` + `repl.ts` + `config.js`,
  `meta.ts`, `index.ts`, `vendor.d.ts`, `tsconfig.json`, `vitest.config.ts`.
- Dangling-tool_use invariant: never-history-without-result — aborted/dropped
  mid-JSON tool calls become text markers or synthetic cancelled tool_results;
  verified by the abort test (every tool_use has a matching tool_result).
- Read-before-Edit discipline: readFiles map persists across turns on AgentLoop;
  Edit/Write require prior Read, mtime freshness guards reject stale edits.
- Provider integration: consumes `@harness-studio/providers` adapters (mock +
  OpenAI-style + Anthropic stub kernels); deltas surfaced as `message.delta` /
  `thinking.delta` runtime events; tool ids unique via `mock_<name>_<seq>`.
- Tools: Read embeds line-continuation note only when `limit` is absent; Glob
  via fast-glob (forward-slash normalized output); Grep via vendored rg
  (`--json` schema: file paths read from `data.path.text`), forced cwd =
  workspaceRoot; Bash on Windows via `cmd.exe /d /s /c` with process-tree kill
  (`taskkill /T /F /PID`); pre/post hook pipeline incl. deny → isError
  tool_result for guard semantics.
- CLI: `harness run "<task>" --provider mock --script steps.json --cwd dir
  --max-turns N --json`. Mock script loader accepts flat `{steps:[...]}` /
  array-of-turn-scripts / `{scripts:[[turn],...]}` (per-turn FIFO, last
  repeats); final turn authored as text+`finish:stop` so the gate exits cleanly.

**Tests — 27 total (19 tools, 7 loop, 1 CLI gate)**
- `tests/tools.test.ts`: Read/Write/Edit/Glob/Grep/Bash behaviors incl.
  no-match paths, glob filters, count modes, process-tree abort.
- `tests/agent-loop.test.ts`: text-only stop, tool batch recovery, duplicate
  tool ids, error-out steps, guard-deny, max-turns, abort with dangling
  tool_use closure, per-turn script makeLoop.
- `tests/cli-gate.test.ts` + `tests/fixtures/gate-repo/`: master §3 Phase 3
  headless gate — baseline `node calc.test.js` exits 1 → agent loop (mock
  provider, 6-turn cap) runs Bash/Read/Read/Edit/Bash over 2 turns → post-run
  `node calc.test.js` prints "All tests pass"; calc.js contains the fixed
  source; JSON summary `status=success`, `stopReason=stop`.

**Verified — Phase 3 acceptance gate**
- `npm run build` exit 0 (all 5 workspaces).
- `npm test` exit 0: 11/11 files, 85/85 tests (27 harness + 58 providers).
- `npm run doctor`: 11/11 ok.
- Manual CLI gate re-verified standalone against a temp copy of the fixture
  repo (same result as the vitest gate test).
- Clean-room: harness prompts, schemas, and loop logic entirely original;
  dependencies used (fast-glob, @vscode/ripgrep) credited in
  `THIRD_PARTY_NOTICES.md`.

**Left for Phase 4**
- Permissions engine + hooks config surfaces, sessions/checkpoints storage
  (better-sqlite3), todos, compaction (`@harness-studio/harness` extends to
  session persistence; MCP SDK runtime dep lands in Phase 4 per spec 8).
- LLM-provider real-adapter wiring follows in Phase 5 (CLI keys via keyring).

## Phase 4 — permissions, hooks, sessions, todos, compaction (2026-10-27)

**Delivered — per specs 3, 4, 8, 9, 11 (`docs/spec/permissions.md`,
`hooks.md`, `sessions.md`, `context-compaction.md`, part of `mcp.md` land) and
master §7.1 pipeline order: permission → PreToolUse hooks → zod validation →
checkpoint snapshot → execute → spill → PostToolUse hooks**

- `permissions/`: `path-guard.ts` (realpath-collapsed workspace roots, relative
  paths anchored on the workspace root), `rules.ts` (original rule grammar
  `Tool(pattern)` + builtin deny list: .env / key material / vault.enc), `modes.ts`
  (default / acceptEdits / plan / bypass default-effect table), `load.ts`
  (`permissions.allow|deny` from project/user settings files), `engine.ts`
  (eval order deny > ask > allow > path-guard > mode default; suspending
  `check()` with pending-ask promises; `resolve()` apply allow_once/allow_session/
  allow_project (persisted to `.harness/settings.local.json`); `onRequest`/
  `onResolve` callbacks; `headlessAutoDeny` policy → inline deny carrying
  `--allow "<suggestedRule>"` guidance; `YieldOrder` mirrors the "deny first"
  semantics).
- `hooks/`: `events.ts` (zod-validated hook configs: PreToolUse / PostToolUse /
  PreCompact / PostCompact / SessionStart / Stop; matcher filtering), `runner.ts`
  (spawn hook command with HARNESS_PROJECT_DIR / HARNESS_SESSION_ID env; exit 0 →
  parse stdout JSON (deny/decision/updatedInput/additionalContext), exit 2 →
  hard block with stderr fed to the model, per-hook timeout (default 15s,
  max 600s) kills the whole process tree on expiry).
- `sessions/`: `sqlite-store.ts` (better-sqlite3: sessions, messages (seq
  numbers), tool_calls, permission log, checkpoints, todos; busy-retry writes;
  `:memory:` and file paths), `checkpoints.ts` (`TurnCheckpointer` —
  content-addressed blobs under `<dataDir>/checkpoints/<session>/<ckptId>/blobs/
  <sha[:2]>/<sha>`, per-turn manifests with absent/skipped flags, `revertTo`
  restores byte-exact (sha-verified), deletes files created after the target
  checkpoint (including later-turn creations), skips >50 MB files).
- `context/`: `spill.ts` (SpillStore: tool output >30k chars →
  `<dataDir>/spill/<session>/<toolUseId>.txt` + `SPILLED:` excerpt with line
  range + Read hint, `spill_path`/`spill_lines` meta), `compaction.ts`
  (auto-compaction at budgetFraction of context window: LLM summarizer →
  summary message + retained tail ≤ 0.60×window, clean boundary — summary is a
  user message, history never begins on a tool_result holder; extractive
  fallback summarizer "## Goal/(no goal text…)/Key messages/Dropped").
- `tools/todo.ts`: TodoWrite — validation (unique ids, known statuses,
  ≥1 todo), persists via store.setTodos, emits `todos.updated`; warns (not
  fails) on more than one `in_progress`.
- `turn-executor.ts`: real Phase 4 pipeline `ToolPipeline{permissions, hooks,
  checkpointer, spill, store, sessionId}` + per-turn `turnId` (`t<turnId>`
  checkpoints), checkpoint event per mutating call, spill/truncate stage,
  hook annotation aggregation (`meta.hook_context`).
- `agent-loop.ts` wiring: pushHistory (persist + seq), auto-compaction at turn
  start, permissions onRequest/onResolve → runtime events, todos.onTodos,
  execution pipeline + spill + checkpointer + store/sessionId.
- `runtime-events.ts`: new events — permission.requested / permission.resolved,
  todos.updated, checkpoint.created, compaction.started / compaction.completed
  (beforeTokens / afterTokens), context.budget carries `compacted` flag.
- CLI (`harness run`): `--permission-mode default|acceptEdits|plan|bypass`,
  `--allow "Tool(rule)"` / `--deny ...` (loader-backed), session store + spill +
  checkpointer wired (HARNESS_DATA_DIR override, default
  `%APPDATA%/HarnessStudio/harness.db`), headless auto-deny engine (unless
  bypass), `harness revert <sessionId> <ckptId>` side command.
- `tests/cli-gate.test.ts` extends the Phase 3 gate with
  `--allow "Bash(node:*)"` / `--allow "Edit(**)"` and temp `HARNESS_DATA_DIR`.

**Tests — 14 new Phase 4 tests (41 total harness tests)**
- Permissions: suspend → block (no file created) → resolve allow_session →
  later identical ask auto-approved (exactly 1 permission.requested); deny →
  isError tool_result carrying feedback + `meta.denied_by_permissions`; headless
  auto-deny resolves without hanging and suggests the allow rule; allow_project
  persists to settings.local.json and a fresh engine allows the call.
- Hooks: PreToolUse exit 2 hard-blocks Bash (stderr surfaced, meta
  denied_by_hook); JSON stdout mutates tool input (command executed with
  updatedInput and WRONG variant absent); PostToolUse additionalContext lands in
  `meta.hook_context`.
- Checkpoints: 2 mutating calls → 2 checkpoint.created events; revertTo t1 →
  `restored [a.txt]` + `deleted [b.txt]` (post-checkpoint creation) +
  byte-exact alpha restore (sha-verified); 60 MB file → skipped (tool not
  blocked).
- TodoWrite: persists 3 rows + emits todos.updated with items; two in_progress
  → warning text but isError not set.
- Compaction: small-window model + seeded history → compaction events,
  summary message first (clean header, model-provided summary text), history
  shrinks; no summarizer → extractive fallback with Goal section marker.
- Spill: 40k-char Bash output → meta.spilled=true, `SPILLED:` hint, spill file
  exists, ≥40k chars.

**Incidents fixed during Phase 4 (root causes, for future reference)**
- `harness-studio\packages\harness\src\permissions\path-guard.ts`: relative
  paths resolved against `process.cwd()` (anchored on the workspace root now) —
  made every relative Write/Edit ask/spill outside the workspace.
- Path inside test mixed `/` + `\` separators (guard startedWith) → the
  `/`-normalized compare now uses forward-slash prefix only.
- `PermissionEngine` headless flag stored nowhere → check() hung awaiting a
  pending that never registered (pending created for the ask but pending
  resolution never resolved / headless default).
- `SessionStore.createSession` required all column params; now optional
  columns default NULL.
- `checkpoint.snapshotCall` anchored relative paths on cwd; now resolves
  against workspaceRoot. `revertTo` also deletes later-turn created files (via
  later manifests' absent-at-snapshot entries).
- `Bash` tool quoting: cmd spawning with node's auto-arg quoting mangled
  `node -p "2+3"` (executed as the string "2+3"); fixed via
  `windowsVerbatimArguments: true` for the cmd.exe branch.
- Tests wrote to existing files without Read first (spec 1 freshness) →
  checkpoint test seeds a Read before the overwrite.

**Verified — Phase 4 acceptance gate**
- `npm run build` exit 0 (all 5 workspaces).
- `npm test` exit 0: harness 41/41 (4 files), providers 58/58 (8 files).
- `npm run doctor`: 11/11 ok.
- Clean-room: permission grammar/rule semantics, hook event JSON, checkpoint
  structures and the todo schema are original designs (no copied schema/
  prompt/regex from claude-code or _ext/opencode).

**Known limitations (accepted for v1)**
- Checkpoint snapshots cover file-target tools only (Write/Edit file_path /
  notebook_path / pattern); Bash-mutated files are NOT snapshotted.
- TodoWrite allows >1 in_progress (warning, per Claude semantics).
- `allow_session` is engine-lifetime: allow_once behaves like allow_session.
- Spill only intercepts tool output text (not images / parallel-batch tool
  streams).

**Left for Phase 5**
- `packages/harness` MCP client runtime (spec 8; SDK already doctor-green),
  provider wiring for real-model sessions (Phase 5 CLI keys via keyring),
  skills memory-files plan-mode slash-commands subagents per the master
  phase plan §§5-12.

## Phase 5 — Subagents, Skills, Slash Commands, MCP Client, Plan Mode + Parity Gate (2026-10-28)

**Changed**
- `subagents/builtins.ts` + `subagents/registry.ts` (spec 5): Task tool with
  built-ins `general-purpose` / `explore` / `plan` defined in code (explore and
  plan are strictly read-only toolsets, never writable from disk); custom
  `.harness/agents/*.md` via `loadAgents(cwd, home)`, built-ins win. Child
  toolset = `agent.tools ∩ parent tools` (hidden tools surface as unknown-tool
  errors), depth cap 2, child runtime events wrapped as `subagent.event
  {parentToolCallId, childEvent}`, final report ≤ 8,000 chars returned as the
  Task tool_result with `meta.subagent`, child usage folded into the parent's
  cumulative totals.
- `skills/skills.ts` (spec 6): `skillRoots(cwd, home)` order [compat, user,
  project] with later-wins precedence (project > user > compat); directory
  `skills/name/SKILL.md` and flat `skills/name.md` both supported;
  `autoinvoke: false` hides a skill from the catalog but keeps it loadable by
  id; bodies truncated at 50 kB. Skill tool loads by id and lists available ids
  on unknown-id errors.
- `commands/` (spec 7): `builtins.ts` (built-in slash commands win id
  collisions; includes /plan toggle, /memory, /init), `custom.ts` loader +
  expansion, `router.ts` + `repl.ts` resolution. Custom id is path-derived
  (`teams/release.md` → `teams/release`); `$ARGUMENTS` substitutes raw (quotes
  preserved), `$1..$9` via splitArgs (quoted groups unquoted); `@file` inlines
  file content (≤ 50 kB, missing file → `ok:false`); malformed frontmatter
  tolerated during scan.
- `mcp/` (spec 8): `manager.ts` stdio/HTTP client over
  @modelcontextprotocol/sdk 1.32.2 — bridged tools named `mcp__<server>__<tool>`,
  zod raw shapes registered at registerTool (no client-side parse),
  `readOnlyHint` honored for permission classification, draft-07 enforcement at
  call time; `client.onclose` assigned as a property; one auto-reconnect with
  2 s backoff — a second close latches status `error` with reason containing
  "already used"; `refreshEntry` re-registers only that server's bridgedNames.
  `config.ts` + `validate.ts` parse `mcpServers` blocks; health/status surfaced.
- Suspension engines (`loop/questions.ts`, `tools/ask-user.ts`,
  `tools/exit-plan.ts`): AskUser (single/multi-select + free text; empty
  question refused) and ExitPlanMode (plan approval card → approve/reject/
  keep-planning) suspend the turn and resolve via REPL or REST events.
- Plan mode (spec 12): `agent-loop.ts` filters the tool schemas surfaced to the
  model to `read` + `session` categories when `mode === "plan"`;
  `permissions/engine.ts` still denies mutating calls authoritatively (defense
  in depth); ExitPlanMode works only in plan mode; plan instruction block in
  `prompts/assembly.ts`.
- Memory files: `prompts/assembly.ts` injects AGENTS.md (with imports) +
  environment metadata + skill catalog headers; /memory opens it, /init
  generates a starter.
- `tools/grep.ts`: security fix — Grep now jails its `path` argument through
  `safeResolveInside` (same contract as Glob): a search root outside the
  workspace (traversal or absolute) is refused with "Path escapes the
  workspace root".
- Root `package.json`: `verify:harness` script. `scripts/verify-harness.ts` +
  `docs/parity-report.md`: self-contained 12-check parity runner (vite-node,
  real AgentLoop + MockProvider + real temp workspaces, tiny assert runner —
  no vitest dep) 1:1 with the Section 13 parity matrix; prints the pass/fail
  table, writes `docs/parity-report.md`, exits 1 on any failure.

**Tests — 37 new Phase 5 tests (78 total harness tests)**
- `tests/phase5.test.ts` 32/32: skills (roots precedence, autoinvoke hidden,
  50 kB truncation, unknown-id hint), subagents (toolset intersection, depth
  cap, nested events, report cap, usage folding), AskUser suspension,
  ExitPlanMode/PlanApprovalEngine, slash commands (path ids, built-in
  collision, $1/$ARGUMENTS/@file), memory files + system prompt assembly, plan
  mode tool-schema filter + engine still denies mutations.
- `tests/phase5-mcp.test.ts` 5/5: stdio round-trip against the fixture server,
  permission enforcement (allow rule / headless deny hint), single
  auto-reconnect lifecycle (second close → error "already used").

**Parity suite — `npm run verify:harness` 12/12 PASS (docs/parity-report.md)**
- #01 multi-turn tool chain Glob→Grep→Read→Edit→Bash with a self-verifying
  check.js gate; #02 read-before-Write + stale-mtime guards + re-Read restore;
  #03 parallel Reads (concurrency signature) vs sequential mutating Writes
  (input order); #04 permission ask suspend → allow_session auto-approve →
  allow_project persistence → deny feedback; #05 path jail (lexical refusals at
  tools, junction/absolute realpath escapes escalate to ask "outside the
  workspace" and deny headless); #06 PreToolUse exit-2 block + JSON
  updatedInput rewrite executed; #07 TodoWrite SQLite rows + todos.updated;
  #08 Task(explore) child guardrails (report returned, hidden Write never
  executed, nested events + usage folded); #09 skill load + slash expansion
  ($1 quoted group, raw $ARGUMENTS, @file inline, malformed frontmatter
  tolerated); #10 MCP stdio round-trip (42 / flag-ok) + draft-07 enforcement +
  allow rule + headless deny hint; #11 checkpoint revert byte-exact (restored
  [a.txt], deleted [b.txt]) + auto-compaction (summary header, watermark);
  #12 provider switch — mid-stream abort on a custom adapter closes cleanly,
  provider B seeded with A's history keeps the tool_use/tool_result invariant
  across the merged history.

**Incidents fixed during Phase 5 (root causes, for future reference)**
- `tools/grep.ts` had no path jail while Glob/Read/Write did — searches outside
  the workspace root worked; fixed via `safeResolveInside` (found by parity
  check #5).
- `Write` records its read state AFTER writing, so Write-after-own-Write in the
  same session succeeds; the unread-overwrite refusal applies only to files the
  harness never wrote this session (externally created). Drift guards differ:
  Edit → "modified since Read (mtime drift)", Write → "externally modified
  since Read (mtime drift)"; both DELETE the read state on drift, so a
  following Edit reports "has not been Read" until re-Read.
- Permission realpath contract: an outside-workspace target (junction collapse
  included) is not auto-denied interactively — it escalates to `ask` with
  reason "outside the workspace"; headless auto-deny refuses with feedback
  carrying the `--allow` rule hint (the feedback does not repeat the reason).
- The engine emits `tool_call.started` twice per toolUseId (stream assembly +
  batch execution) — dedupe by id when counting. `tool_result.recorded` is
  batch-emitted AFTER all calls in a batch complete (concurrency signature:
  last execution start precedes the first recorded result).
- Unknown tool calls (e.g. the explore child's Write) return an isError
  tool_result `Unknown tool "<name>". Available: …` with `meta.unknown_tool` —
  this is what represses tools hidden from a subagent's toolset.
- MockProvider scripts replay the LAST script forever when exhausted → always
  end suites with a trailing STOP script, or later turns replay and inflate
  event counts.

**Verified — Phase 5 acceptance gate**
- `npm run build` exit 0 (all 5 workspaces).
- `npm test` exit 0: harness 78/78 (6 files, incl. the two phase5 suites with
  37 tests), providers 58/58 (8 files).
- `npm run doctor`: 11/11 ok.
- `npm run verify:harness`: 12/12 PASS → `docs/parity-report.md` ("Section 13
  parity SATISFIED").
- Clean-room: subagent guardrails, skill catalog/precedence, slash grammar, MCP
  bridging/permission mapping, plan-mode filtering and the parity matrix
  implementation are original designs — no code, schemas or prompts copied from
  @anthropic-ai/claude-code or the local OpenCode checkout. MockProvider
  fixtures only (no live-model spend).

**Known limitations (accepted for v1)**
- MCP auto-reconnect is single-shot (one 2 s backoff); a second close latches
  status error ("already used") until an explicit reconnect.
- Subagent depth cap 2; child report truncated at 8,000 chars; child todo/
  permission state is not shared with the parent.
- Skill bodies and `@file` inline expansions capped at 50 kB; missing @file →
  `ok:false` (no partial expansion).
- Plan mode filters model-facing tool schemas; the permission engine remains
  the authoritative mutation blocker (schema filtering is UX, not enforcement).
- `verify:harness` requires `npm run build` first (vite-node resolves the
  workspace dists).

**Left for Phase 6**
- Fastify backend server (`packages/server`): Section 11 REST + SSE API with
  automated contract + SSE streaming + fault-injection tests; OS Key Vault
  (keys retrieved in-memory only at outbound adapter calls); session store
  exposure over HTTP.
- Cross-provider default-model resolution ([Provider 3] note: adapters only,
  Phase 9).

## Phase 6 — Fastify backend server + REST/SSE API + Key Vault (2026-10-29)

**Changed**
- Implemented `packages/server`: `app.ts` (build/listen/close), `start.ts`
  (CLI entry), `context.ts` (single store/hub/vault/settings/MCP/runtime graph),
  `errors.ts` (JSON error envelope + zod parse/send helpers), `settings.ts`,
  `workspace.ts` (inspection, fuzzy `@` search, path validation), `index.ts`.
- REST surface (all 29 §10.1 method/path entries + the §10.2 SSE route):
  - health/workspace: `GET /api/health`, `GET|PUT /api/workspace`,
    `GET /api/workspace/files`;
  - sessions: list/create, hydrate, PATCH, DELETE, fork, messages, abort,
    compact, revert, plus `POST /api/permissions/:requestId` and
    `POST /api/questions/:questionId`;
  - providers: list, `POST /api/providers/:id/test`, `POST /api/providers/custom`;
  - vault: `GET|POST /api/vault/keys`, `DELETE /api/vault/keys/:keyId`;
  - MCP: list/add/delete/restart; catalog; `GET|PUT /api/settings`;
  - SSE: `GET /api/sessions/:id/events` (snapshot, replay, live tail).
- `session/manager.ts`: one `SessionStore` + one `McpManager` per server, one
  runtime (permissions/hooks/checkpointer/questions/plan) per session and a
  lazily created `AgentLoop`; history rehydrates from SQLite after abort/delete;
  slash-command dispatch, usage/cost accounting, pending-approval snapshot.
- `hub/translator.ts` maps engine runtime events onto the §10.2 catalog
  (including `subagent.event`, `plan.requested`, compaction and checkpoint
  frames); `hub/hub.ts` owns durable publish (SQLite + ring), snapshot attach,
  `Last-Event-ID` replay, `resync` on log gaps, 15 s heartbeats and redaction of
  every outbound/replayed payload.
- `middleware/auth.ts`: DNS-rebinding/CSRF checks (Host + Origin) for loopback,
  bearer token for any non-loopback bind, constant-time comparison, per-IP
  failure lockout.
- `vault/`: keyring-first store, passphrase-encrypted file fallback, memory
  store for tests, `status()`/`authContext()`/`sanitizeEnv()`, and a global
  redactor shared by logs, SSE fan-out and replay.
- `mcp/controller.ts`: add/remove/restart, live status + discovered tools,
  bridged tool list and prompt commands; workspace-scoped.
- Extended `packages/shared/src/dtos.ts` with zod schemas for every request,
  response and query (session detail, SSE query params, MCP add body, custom
  provider, vault key, permission/question resolutions).

**Design notes (settled here, do not re-litigate in Phase 7)**
- Fastify 5 + `@fastify/cors` 10. Request bodies/query/params are parsed with
  zod helpers (`parseBody`/`parseQuery`/`parseParams`), and every response is
  validated by `sendParsed` — a contract mismatch becomes `500 internal.contract`
  instead of leaking a malformed payload.
- Status codes: create session/fork/MCP/custom provider/vault write → 201;
  message submit → `202 {turnId}`; PATCH/DELETE → `{ok}`; abort → `{aborted}`;
  permission/question resolution → `{resolved}`. Errors share
  `{ error: { code, message, details? } }`.
- Turn submission is fire-and-forget. The engine emits `turn.started` and
  `turn.completed`; the server never duplicates them. `stopReason:"cancelled"`
  becomes `turn.aborted`, `"error"` becomes `turn.error`.
- `AgentLoop.abort()` permanently aborts its controller, so the runtime sets
  `loop = null` after a cancelled turn and rebuilds it from SQLite history on
  the next submission.
- SSE snapshot frames share the attach-time log id (`boundary`); events
  published while the snapshot is being built get higher ids and flush after
  it, so the client frontier never moves backwards. A `Last-Event-ID` older
  than the retained log yields `resync` rather than silent frame loss.
- `permission.resolved` for allow decisions comes from the engine's resolve
  hook (no tool result follows); deny/headless paths emit it from the turn
  executor alongside the tool result, avoiding duplicates.
- Slash builtins execute server-side and return a synthetic `turnId` with
  `session.updated {kind:"command.output"}`; `prompt`/`mcp_prompt` commands are
  submitted as user text; unknown commands are 400.
- The session list is scoped to the active workspace (`?workspace=` overrides);
  switching workspace is refused while any session is busy (`409
  workspace.busy`) and then updates workspace/settings/MCP roots together.
- Custom provider profiles are stored as OpenAI-compatible profiles with a
  `baseUrl` override; no bespoke protocol adapters in v1.
- Vault is keyring-first with an encrypted-file passphrase fallback; neither
  available → `VAULT_UNAVAILABLE`. Secrets are held in memory only and redacted
  before persistence or fan-out.

**Incidents fixed during Phase 6**
- Wildcard binds (`0.0.0.0`, `::`) were classified as loopback, which would have
  skipped bearer auth on an internet-facing socket; removed from the loopback
  set so they always require a token.
- `requireDirectory` threw inside its own `try`, turning both "missing" and
  "not a directory" into 404 and masking the second branch; it now raises
  `400 request.invalid` (it is only used for caller-supplied bodies).
- Test fixtures inherited the real `%USERPROFILE%`, so a settings test wrote
  `~/.harness/settings.json`; every test app now gets a throwaway home and the
  polluted file was deleted.
- The SSE contract test assumed a strictly increasing id ramp; snapshot frames
  legitimately share one boundary id, so it now asserts non-decreasing ids
  overall and strictly increasing turn-lifecycle ids.
- The workspace-switch test aborted before restoring the original root when its
  status assertion failed, cascading into session-list/settings failures; the
  status fix restored ordering (the test still restores the root).

**Verified — Phase 6 acceptance gate**
- `npm run build` exit 0 (all 5 workspaces).
- `npm test` exit 0: harness 78/78, providers 58/58, server 64/64 across seven
  files (contract, SSE/replay, translator+hub, vault, auth, fault injection,
  checkpoint revert).
- `npm run doctor`: 11/11 ok.
- `npm run verify:harness`: 12/12 PASS (Stage C parity unchanged).
- Fault-injection coverage: provider stream errors → `turn.error` with a
  reusable session; mid-stream abort → `turn.aborted` then a fresh turn;
  `turn.busy` and `workspace.busy` guards; suspended permissions/questions
  resumed over REST with stale-id 404s; vault secrets never appear in SSE
  frames or the replay log.
- Clean-room: the hub, translator, auth guard, runtime manager and vault are
  original designs; no code or schemas copied from `@anthropic-ai/claude-code`
  or the local OpenCode checkout. MockProvider fixtures only (no live spend).

**Known limitations (accepted for v1)**
- `tool.output_delta` is not emitted yet: builtin Bash buffers stdout until the
  process exits, so there is no incremental stream to forward. `tool.running`
  and `tool.completed` carry the full result; the UI must not block on deltas.
- `question.resolved` and plan verdicts are folded into `session.updated`
  because §10.2 has no dedicated event for them.
- DPAPI-backed file encryption is deferred to Phase 8; the fallback encrypts
  with a passphrase from `HARNESS_VAULT_PASSPHRASE`.
- `POST /api/providers/:id/test` performs a real network ping; automated tests
  exercise MockProvider only.
- Heartbeat frames consume SSE sequence ids but are not persisted (replay skips
  them; the resulting gaps are intentional).
- The server defaults to `127.0.0.1:4747`; any non-loopback bind must set
  `HARNESS_AUTH_TOKEN`.

**Left for Phase 7**
- OpenCode-style React UI in `packages/web`: provider/model picker, `/` and `@`
  menus, streaming tool cards with diffs, inline permission/question prompts,
  live Todo panel, session fork/resume — wired to this server and proven with
  Playwright E2E.


## Phase 7 - OpenCode-style React UI + Playwright E2E (2026-10-29)

**Changed**
- Implemented `packages/web` as a Vite 6 + React 18 + Tailwind 4 + Zustand app
  (no component library; every primitive is local, per the clean-room rule):
  - shell: `app/App.tsx`, `main.tsx` (StrictMode), `styles/index.css`
    (theme tokens for dark/light, density, diff/state colours);
  - chrome: `Header` (session title, provider/model pill, permission-mode pill,
    theme + settings), `SessionRail` (workspace, new session, search, grouped
    by day), `Inspector` (Todos / Files / Checkpoints tabs), `SettingsDrawer`
    (providers, vault keys, MCP, settings), `WorkspaceDialog`, `Toast`;
  - transcript: `SessionStream` (user turns, assistant text, thinking blocks,
    tool cards, inline approvals), `ToolCard` (state badges, +N/-M diff stats,
    collapsible output), `DiffView`, `Markdown` (inline code, fenced blocks,
    lists, links - no `dangerouslySetInnerHTML`), `ApprovalStack`
    (permission / question / plan cards);
  - composer: `Composer` with `/` command menu, `@` file mention menu
    (fuzzy-ranked from `GET /api/workspace/files`), attachment pills, stop
    button, Tab agent cycle (Build / Plan / Explore), Shift+Tab permission-mode
    cycle, Esc-esc abort, keyboard-first hints; `ModelPicker`
    (grouped by provider, searchable, capability glyphs, pricing).
- `lib/`: `api.ts` (typed fetch client, `ApiError` with code/message/status),
  `events.ts` (EventSource wrapper + `resync` fallback), `parts.ts` (single
  transcript projection shared by SSE and REST hydration), `diff.ts` (LCS line
  diff for tool input and permission previews), `fuzzy.ts`, `format.ts`,
  `tool-meta.ts` (per-tool icon/label/summary, read-only hints).
- `store/app.ts`: providers/catalog/workspace/session-list/settings/MCP state,
  theme + density persistence, toast queue. `store/session.ts`: session
  machine - hydrate -> attach SSE -> apply incrementally; tool lifecycle,
  thinking deltas, todos, checkpoints, usage, suspension stack (approval /
  question / plan), send / abort / fork / revert / resolve / setModel.
- Server/shared additions required by the UI (contract-compatible, optional
  fields only): `inputCostPerMTok` / `outputCostPerMTok` on provider models in
  `ProviderListResponseSchema`, `ProviderCustomBodySchema.models` and
  `toModelView` (emitted only when the catalog publishes pricing).
- `packages/web/tests/e2e/run.mjs`: Phase 7 gate harness - plain Node +
  the `playwright` library (no `@playwright/test` in this repo), programmatic
  Vite server, throwaway workspace (`AGENTS.md`, `src/alpha.ts`, `src/beta.ts`),
  temp data dir + user home, in-memory SQLite, `MemorySecretStore` vault, and a
  scripted `MockProvider` (thinking + TodoWrite, Read + Edit, Bash, final text).

**Verified - Phase 7 acceptance gate**
- `npm run test:e2e --workspace @harness-studio/web`: PASS - 6 scenarios,
  31 assertions, 0 page errors:
  1. shell boots and hydrates the seeded session (title, rail, inspector);
  2. provider/model picker: active marker, search, switch to an Anthropic
     model and back to `mock/mock-scripted`, pill follows the selection;
  3. `/` menu lists builtin commands and closes on Escape; `@` menu inserts
     `@src/alpha.ts` and renders exactly one attachment pill;
  4. streaming turn: thinking text arrives live, the Todo panel shows three
     items with one `in_progress`, `Read` card streams, the `Edit` banner shows
     the target file plus a diff preview containing `return 42`, both `Edit`
     and `Bash` approve inline, final assistant text streams, stop button
     clears;
  5. completed transcript: Bash card shows captured `hello-e2e`, Edit card
     header shows `+1` / `-1` and the diff row, Read card shows the original
     source, `src/alpha.ts` really changed on disk, inspector lists
     `alpha.ts` and the completed todos;
  6. fork from the first user turn -> `E2E session (fork)` with exactly one
     user turn and no tool calls, survives a full reload; re-opening the
     original URL rehydrates attachment pills, thinking block, TodoWrite /
     Read / Edit / Bash cards, diff stats, output and the todo list.
- `npm run build` exit 0 (shared, providers, harness, server, web; web bundle
  242.53 kB JS / 22.73 kB CSS, gzip 72.61 / 5.39 kB).
- `npm test` exit 0: harness 78/78, providers 58/58, server 64/64 (200 tests).
- `npm run doctor`: 11/11 ok. `npm run verify:harness`: 12/12 PASS.
- `npm run typecheck --workspace @harness-studio/web` clean.
- Clean-room: layout, components, tokens, store and the E2E harness are
  original; OpenCode informed patterns only (rail/stream/inspector split,
  part-based transcript, composer grammar). No source, CSS or copy lifted.

**Design decisions recorded**
- One part model (`lib/parts.ts`) is fed by both SSE frames and the REST
  snapshot, so replayed sessions render identically to streamed ones.
- `tool.completed` triggers a `GET /api/sessions/:id` merge (authoritative tool
  output/state); turn end reloads the full transcript. This keeps SSE handling
  simple and makes reload/hydration the single source of truth.
- Permission diff previews are derived in the UI from tool input
  (`diffFromToolInput`); the server still does not populate `diffPreview`.
- Plan-card "Request Changes" sends `approved: false` (server `keep_planning`);
  there is no feedback channel in the contract, so the card tells the user to
  type the revision as the next message.
- `data-testid` hooks (`tool-card`, `data-hs-tool`, `data-hs-state`,
  `permission-banner`, `todo-item[data-status]`, `diff-row-add`, ...) are the
  E2E contract and are stable public selectors for the UI.

**Known limitations (accepted for v1)**
- Clipboard paste of image bytes is out of scope. System uploads are supported: the
  composer **Attach** button and drag-and-drop copy files into
  `<workspace>/.harness/uploads/<sessionId>/` (25 MiB each, names sanitised to one
  segment, collisions kept as `name (1).ext`), then send them as ordinary attachment
  paths. Removing a pill deletes its file; deleting the session deletes the folder.
- Subagent nested timelines are live-only; after a reload a `Task` card shows
  the final output, because child events are not persisted as messages.
- "Revert last turn" appears only on the newest user turn (messages carry no
  turn id); the header and the Checkpoints tab expose the full revert list.
- The web `tsconfig.json` intentionally type-checks `src` only: the root has a
  hoisted Vite 8 while `packages/web` runs Vite 6, and `vite.config.ts` types
  would otherwise clash.
- The E2E gate needs `packages/server/dist` (it imports `@harness-studio/server`
  from `dist`), so it runs after a build.

**Left for Phase 8**
- Security hardening gate: secret handling audit, CSP/security headers for the
  packaged UI, path-jail and prompt-injection regression suite, DPAPI-backed
  vault file encryption, dependency/licence audit.


## Phase 8 — Security & Hardening (2026-10-29)

**Changed**
- `packages/harness/src/env.ts` (new): default-deny, shape-based child environment
  sanitizer. Credential-suffixed names (`*_API_KEY`, `*_TOKEN`, `*_SECRET`,
  `*_PASSWORD`, `*_PASSWD`, `*_CREDENTIALS`, …) are stripped; socket paths and
  `ctx.extra.envWhitelist` survive. Wired into the Bash spawn and the MCP stdio
  spawn; `Vault.sanitizeEnv` delegates to the same function (S4).
- `packages/harness/src/net/ssrf.ts` (new) + `packages/harness/src/tools/webfetch.ts`
  (new): WebFetch accepts credential-free HTTP(S) only, refuses dotted/decimal/
  octal IPv4, IPv6, IPv4-mapped IPv6 and every non-public v4/v6 range, resolves
  DNS and requires every answer to be public, rejects `*.localhost`/`*.internal`
  names, re-validates each redirect hop (max 3), caps downloads at 5 MB (S8).
- `packages/harness/src/permissions/modes.ts`: `resolveRequestedMode` accepts
  `bypass` only from `user`/`cli`/`session`; project/user settings downgrade to
  `default` with a reason. Session creation reads the project `permissionMode`
  through it and logs the downgrade (S9).
- `packages/harness/src/permissions/engine.ts` (S6): `.env.example`/`.env.sample`/
  `.env.template` allow-listed before the `.env.*` deny rule; added `.netrc`,
  `.npmrc`, `.pgpass`, `.git-credentials`; `sensitiveFileInCommand` runs on Bash
  and returns `ask` in non-bypass modes; plan mode denies commands that mention a
  protected file.
- `packages/harness/src/mcp/config.ts` (S10): ref-aware plaintext detection
  (`Bearer ${secret:key}` is allowed; any other literal next to a ref is not),
  aggregated field errors, `resolveSecretRefs` exported from the harness root.
- `packages/server/src/logging.ts` (new): opt-in redacted file logger (5 MB cap,
  owner-only where supported, default stderr-only). The Fastify error handler and
  `SseHub.publish` scrub through `globalRedactor` (S3).
- `packages/server/src/mcp/controller.ts`: plaintext-secret parse failures map to
  400 instead of 404.
- Web (S9): entering bypass requires `window.confirm`; a persistent red
  `role="alert"` banner (`data-testid="bypass-banner"`) renders while bypass is
  active and disappears on exit.
- `.gitignore`: `.env*` (+ `!.env.example`, `!.env.sample`), `vault.enc`, `*.enc`,
  `*.db`/`-wal`/`-shm`/`-journal`, `*.log`, `logs/`, `.harness/settings.local.json`,
  `.harness/cache/`, `.harness/spill/` (S12).
- `tests/security/` (new): `_helpers.ts` (temp workspace/data/log, server factory,
  dist UI static+proxy server, Chromium launcher, page watcher) plus the 12
  master-mandated suites. `vitest.config.security.ts` runs them serially against
  the built packages (`npm run test:security` = build + vitest).
- `docs/security-report.md` (new): control-by-control enforcement map + evidence.

**Verified — Phase 8 acceptance gate**
- `npm run test:security`: **12 files / 65 tests passed**, 0 failed:
  `no-browser-secrets` 1, `vault` 3, `redactor` 5, `child-env` 5, `path-guard` 6,
  `sensitive-files` 9, `origin` 6, `ssrf` 8, `bypass` 4, `mcp-secrets` 8,
  `caps` 7, `gitignore-audit` 3.
- `npm run build` exit 0 (web 243.40 kB JS / 23.24 kB CSS).
- `npm test` exit 0: harness 78/78, providers 58/58, server 64/64.
- `npm run doctor`: 11/11 ok. `npm run verify:harness`: 12/12 PASS.
- `npm run typecheck --workspace @harness-studio/web`: clean.
- `npm run test:e2e --workspace @harness-studio/web`: 6 scenarios / 31
  assertions PASS (no UI regression from the bypass confirmation/banner).

**Design decisions recorded**
- Bypass downgrades are silent-but-logged: config files cannot fail startup
  because of a dangerous mode, and the user sees a warning in the log instead.
- Bash sensitive-file handling is `ask`, not hard-deny: a shell command is text,
  so the scan errs toward a prompt; path tools keep the hard deny. Bypass keeps
  its explicit opt-out semantics (S6 test asserts `cat .env` → `allow` there).
- MCP ref validation allows a literal auth-scheme word next to a reference
  (`Bearer ${secret:token}`) because that is how headers are written; any other
  literal remainder is treated as a plaintext credential.
- Browser security suites boot the built `packages/web/dist` behind a tiny
  static+proxy server: the root hoists Vite 8 while `packages/web` builds with
  Vite 6, and the gate must cover the shipped bundle.
- Security tests run serially and close sockets aggressively
  (`closeAllConnections`) because SSE/keep-alive connections would otherwise
  hold Fastify open.

**Known limitations (accepted for v1)**
- `WebSearch` stays disabled (no backend chosen); SSRF guards cover WebFetch.
- The redactor scrubs registered literals + known token shapes, not arbitrary
  high-entropy strings.
- S12 audits a scratch `git init` repository (this checkout is not a git repo),
  plus a live-tree scan and a pattern-presence check.

**Left for Phase 9**
- Packaging/CLI polish, docs pass, licence/dependency audit, release notes.


## Phase 9 — Packaging, One-Command Launcher & Documentation (2026-10-30)

**Changed**
- `packages/server/src/static.ts` (new): static UI serving with SPA fallback,
  `/api`-never-served-from-disk guard, traversal/dotfile/symlink-rejection,
  hashed-asset immutable caching, `index.html` `no-store`, and shared
  hardening headers (CSP, X-Content-Type-Options, X-Frame-Options: DENY,
  Referrer-Policy, COOP, CORP).
- `packages/server/src/app.ts`: `uiDir` option; registers static UI after API
  routes so exact paths win over the `/*` catch-all.
- `packages/server/src/start.ts`: new `--ui-dir` and `--open`/`--no-open`
  flags; prints the browser URL; launches the default browser (suppressed by
  `HARNESS_NO_OPEN=1`).
- `packages/harness/src/doctor.ts` (new): `harness doctor` — Node ≥ 22,
  workspace/tmp/data writability, SQLite RW, AES-256-GCM self-test, UI bundle
  check, port 4747, optional ripgrep/Playwright/OS-keyring warnings; exit
  non-zero only on hard failures.
- `packages/harness/src/cli.ts`: `harness doctor` dispatch plus a realpath-based
  entrypoint check so the npm bin shim works.
- `scripts/start.mjs` (new): one-command `npm start` launcher — builds if
  dist is missing, spawns the server with `--port=4747 --ui-dir=packages/web/dist
  --open`, forwards signals, exits with the child's status.
- Root `package.json`: added `"start": "node scripts/start.mjs"`.
- `packages/server/tests/static.test.ts` (new): static-serving contract
  (index.html, assets, SPA fallback, missing-asset 404, API JSON 404,
  traversal/dotfile rejection, HEAD, hardening headers).
- `packages/harness/tests/doctor.test.ts` (new): `harness doctor` runs required
  checks and exits 0 from the packed CLI.
- `README.md` rewritten: install, `npm start`, CLI, layout, security, docs links.
- `docs/architecture.md` (new): process model, request lifecycle, transcript,
  persistence, SSE, provider boundary, tools/permissions/hooks, context,
  skills/subagents/MCP, HTTP surface, static UI, security layers, failure &
  recovery, verification map.
- `docs/providers.md` (new): adapter contract, built-in adapter table, model
  catalog, secrets, custom OpenAI-compatible profiles, adding an adapter,
  testing checklist.
- `docs/config.md` (new): env vars, settings scopes, permissions, hooks,
  providers, MCP servers, CLI, server flags, data locations.

**Gate verification**
- `npm run build`: exit 0 (shared → providers → harness → server → web,
  web 243.40 kB JS / 23.24 kB CSS).
- `npm test`: harness 78/78, providers 58/58, server 71/71 (includes the new
  static suite), all workspaces pass.
- `npm run doctor`: 11/11 ok.
- `npx harness doctor` (packed CLI): all required checks pass, exit 0.
- `npm run verify:harness`: 12/12 PASS.
- `npm run test:security`: 12 files / 65 tests, 0 failures.
- `npm start` smoke test (HARNESS_NO_OPEN=1): GET /api/health → 200; GET /
  → 200 `index.html` with CSP + `id="root"`; GET /sessions/demo → 200 HTML
  shell (SPA fallback); GET /assets/index-BUqwh-vu.js → 200 immutable; GET
  /api/nope → 404 JSON; server shut down cleanly on SIGTERM.

**Known limitations (accepted for v1)**
- No bundled browser on non-Windows/macOS; `harness doctor` reports Playwright
  chromium as a warning rather than a failure.
- Web bundled assets are rebuilt on deploy; `index.html` is `no-store` so a
  rebuild is picked up on reload without cache invalidation concerns.
- S12 `.gitignore` audit still targets a scratch `git init` repository.

---

## OpenCode import — providers, MCP, skills, context (2026-10-30)

**Goal**: run Harness Studio on real OpenCode provider definitions; no fabricated
model data; live model import with free-model labelling; MCP servers and skills
from `~/.config/opencode`; Claude Code–style project context.

**Config imported**
- `.opencode/opencode.json`: 16 providers (anthropic, openai, google, openrouter,
  zai, deepseek, groq, xai, moonshot, minimax, cerebras, nvidia, ollama, lmstudio,
  llama.cpp, opencode-zen) + the 15 original MCP servers.
- `.harness/settings.json`: 11 OpenAI-compatible gateways (`customProviders`) with
  per-provider context windows and 7 MCP servers (`mcpServers`, `${secret:KEY}`
  refs only).
- `.harness/skills/`: 15 OpenCode skill packs imported (558 skills, 591
  `SKILL.md` files, ~78 MB).

**Code**
- `packages/providers/src/adapters/openai-compat.ts`: live `GET {baseUrl}/models`
  import, price normalisation, `(free)` labelling, placeholder fallback.
- `packages/providers/src/free-label.ts` (new): idempotent `freeLabel` +
  `isFreePrice`, shared with the OpenRouter adapter (fixes `(free) (free)`).
- `packages/server/src/routes/providers.ts`: `/api/providers` imports live lists
  in parallel with a 5-minute cache, honours keyless loopback gateways, and
  exposes `displayName`.
- `packages/server/src/session/manager.ts`: `resolveProvider` falls back to
  `adapter.listModels()` when the static catalog has no entry.
- `packages/harness/src/skills/skills.ts`: recursive bundle discovery
  (`<pack>/skills/<name>/SKILL.md`), duplicate-install dedupe, `<skill-pack>`
  catalog rows (≈4.3k chars for 558 skills instead of ≈149k).
- `packages/harness/src/tools/skill.ts`: `Skill(id: "<pack>/*")` expands a pack.
- `packages/web/src/components/ModelPicker.tsx` + shared DTO: show
  `displayName` (e.g. "Recursive: Flint (free)") above the raw id.
- `packages/providers/src/models.json`: mock entry retained as an explicitly
  labelled offline fixture (required by the catalog test gate).
- `AGENTS.md`: project context, provider/MCP/skill rules, 128k/200k limits.

**Verification**
- `npm run build`: exit 0.
- `npm test`: harness 83/83, providers 62/62, server 71/71.
- `npx harness doctor`: all checks pass.
- `npm run verify:harness`: 12/12 parity checks.
- `npm run test:security`: 12 files / 65 tests.
- Live smoke (`/api/providers`): 18 providers; OpenRouter imported 420 models,
  19 labelled `(free)`, 0 double-suffixed; unconfigured gateways fall back to a
  single placeholder, no fabricated entries.

## Phase 12 — Billing-failure UX + current model badge (2026-10-30)

**Changed**
- `packages/providers/src/types.ts`: new `payment_required` error kind (`402` +
  `insufficient_quota` / "insufficient credits" bodies) and
  `formatProviderError()`, which turns the raw OpenRouter JSON into
  "Insufficient credits on OpenRouter (HTTP 402). Pick a model labelled
  \"(free)\" … or add credits at <billing URL>."
- `packages/harness/src/loop/agent-loop.ts`: uses `formatProviderError` for both
  stream events and thrown `ProviderRequestError`s.
- `packages/providers/src/adapters/openai-style.ts`: in-stream error chunks now
  take their base kind from the payload `code` (not always `invalid_request`).
- `packages/providers/src/models.json`: `openrouter/auto` no longer claims
  `(free)`/`$0` — the router bills at the routed model's price. That mislabel was
  why a zero-credit account hit HTTP 402.
- `packages/web/src/components/Header.tsx`: new clickable model badge
  (`data-testid="model-badge"`) rendering OpenCode-style
  `Build · <model displayName> · <provider>` with ids in the tooltip.
- `packages/web/src/components/Composer.tsx`: model pill shows `displayName`.
- `packages/web/src/components/ModelPicker.tsx`: "free only" switch and
  free-first sorting so a zero-credit account can find working models fast.
- Fixture server gained a `mock/credits` (HTTP 402) scenario; new tests cover
  status/body classification, `formatProviderError`, and the catalog label.

**Verification**
- `npm run build`: exit 0.
- `npm test`: harness 83/83, providers 69/69, server 71/71.

## Phase 13 — Parity close-out: hooks, plugin eval, LSP (2026-10-31)

**Hooks: 23 events**
- `packages/harness/src/hooks/events.ts`: added `Setup`, `InstructionsLoaded`,
  `ConfigChange`, `WorktreeCreate`, `WorktreeRemove`, `Elicitation`,
  `ElicitationResult`, `TaskCompleted`, `TeammateIdle` to the original 14.
  `HookPayload` carries what each new event needs (`trigger`, `files`,
  `worktree`, `task`, `teammate`, `reason`, `source`).
- Fired where the work happens: `Setup` before the first `SessionStart`,
  `InstructionsLoaded` when the system prompt loads a memory file,
  `ConfigChange` from every settings/MCP/extensions write, `WorktreeCreate` and
  `WorktreeRemove` from the app and `thevel worktree`, `Elicitation` /
  `ElicitationResult` around `AskUser`, and `TaskCompleted` / `TeammateIdle`
  when a subagent run ends. MCP elicitation is not supported, so those two
  bracket the question the agent asks the user instead.

**Plugin eval**
- `packages/harness/src/plugins/eval.ts` + `yaml-lite.ts`: `thevel plugin eval`
  reads `evals/**/case.yaml` or `prompt.md` with `graders/*.md`, runs each case
  in a fresh `thevel -p` child with a temporary workspace, scores `regex`,
  `tool_used`, `tool_order`, `file_exists` and (3-vote, opt-in) `llm` graders,
  runs the with/without-plugin arms, and writes `aggregate-result.json` plus
  `report.html` with a threshold exit code.
- Unsupported parts are refused, not faked: `baseline` graders and
  `context.history_file` fail that case's load; MCP mocks are absent;
  `scaffold_script` needs `--scaffold`. Only `arm: with-only` graders are left
  unscored in the baseline arm.
- `--plugin-dir <folder>` loads an uninstalled plugin's skills, commands and
  agents for one run (hooks and MCP off), matching the opt-in scope of
  `claude plugin eval`.

**LSP**
- `lsp/client.ts`: stdio JSON-RPC with `Content-Length` framing, byte-accurate
  encoding, a chunk reassembler, diagnostics waiters and shutdown.
- `lsp/servers.ts`: built-in entries for TypeScript, Pyright, gopls,
  rust-analyzer, clangd, Lua and Bash; merges plugin `.lsp.json`, user
  `lspServers`, then project `.lsp.json` / `lsp.json` / `lspServers`.
- `lsp/manager.ts` + `tools/lsp.ts`: one `Lsp` tool with diagnostics, hover,
  definition, references and workspace symbols; 1-based positions in tool I/O;
  a missing server is a tool error with its install line.
- Project entries and plugin servers start processes, so they are gated by
  workspace trust and listed in the trust dialog; `/api/lsp` and Settings → LSP
  report what is installed without starting anything.

**Fixes found while testing**
- `parseLspServerMap` rejected every entry that had no `env` (the "absent" and
  "invalid" cases used the same `null`), so no configured server ever loaded.
  Caught by `lsp.test.ts`.

**UI**
- The model badge moved out of the header into `ChatStatusLine` above the
  composer: `Build · <model> · <provider>` plus elapsed time, clickable to open
  the model picker.
- `WorkPanel` is a right-hand dock, not a bottom one: it sits in the right
  column next to the transcript, has a draggable vertical edge and the same
  expand/collapse control the browser/terminal tools use. Width defaults to
  560 px, clamps to 340 px minimum and `min(1200, innerWidth - 620)` maximum
  (a smaller window shrinks the panel), and double-clicking the edge resets it.
- Full screen renders the *same* panel `fixed inset-0`: the running shell and
  the loaded page keep their state, the resize handle is hidden, and Escape (or
  the collapse icon) returns to the docked column. Closing the panel clears full
  screen.
- The right column holds one thing at a time: opening the terminal/browser
  hides the todo/file `Inspector`, and the inspector button swaps back.
  Terminal/browser content scrolls inside the panel, so it can never push the
  transcript or composer out of the viewport.
- The composer pill row now has **Attach** next to Build/model/Ask/Send: a
  hidden multi-file input (10 files per pick, 25 MiB each), drag-and-drop on
  the composer, an `Uploading` state that blocks Send, and pills that show the
  file name with its workspace path in `title`. Uploads are raw bytes to
  `POST /api/sessions/:id/uploads`, land in `.harness/uploads/<sessionId>/`,
  and a pill's × deletes the file (`DELETE …/uploads/:name`). The footer
  paperclip still inserts `@` for workspace mentions.
- The Browser toolbar has a **target** picker: click it, then click any element in
  the page screenshot. The server resolves the point with `elementFromPoint`,
  builds a stable selector, draws an outline that appears in the next screenshot,
  and returns tag/text/rect/styles. A comment card then appends a structured
  `page`/`selector`/`element`/`text`/`change` block to the composer via
  `POST /api/browser/select`; Escape, navigation or closing the panel clears the
  outline (`DELETE /api/browser/selection`).
- Connector rows show live `connected` / `needs_auth` / `error` state with a
  sign-in link and retry, instead of a static "added" badge.

**Verification**
- `npm test`: harness 217/217 (15 files), providers 111/111, server 131/131
  (13 files; the 7 new upload cases included).
- `npm run lint`: no problems; `npm run verify:harness`: 12/12;
  `npm run test:security`: 66/66.
- `npm run test:e2e`: 41 assertions across 6 scenarios (upload, remove,
  re-upload, full turn, fork, reload/hydration) plus 34 settings assertions.
- New tests: `uploads.test.ts` (storage path, image typing, traversal/collision,
  sanitisation, empty/unnamed/oversize/unknown-session rejection, delete and
  session cleanup, attachment context reaching the model), `yaml-lite.test.ts`,
  `plugin-eval.test.ts`, `lsp.test.ts`, the 23-event contract in
  `new-tools.test.ts`, and the `lspServers` trust cases.
- Browser (black box, live server): the Attach input and composer drop zone
  both produce a `201`, the bytes on disk match the picked file, removing the
  pill sends `DELETE` and removes the file, a 26 MiB file is refused client-side
  with a toast and no request, `.png` pills render as images, a real Gemini turn
  carried both attachment paths and survived a reload with both pills, and the
  console stayed clean.
- Browser: the status line names the model and its provider even in a narrow
  column (it wraps instead of truncating), the composer pills wrap instead of
  spilling past the composer edge. The work panel docks to the right edge, spans
  the full column height, expands to the whole viewport for both the terminal
  and the browser, restores on Escape, and keeps `document.scrollWidth`/
  `scrollHeight` equal to the viewport; drag clamps verified at 340/740/980 px
  for an emulated 1600 px window, double-click resets to 560 px, and the console
  is clean.
- Harness subsystem verification (post-annotation, 2026-11-01): `npx thevel doctor`
  all checks pass; `npm run check:directory` all entries answer; `npm run lint`
  clean; `npm run verify:harness` 12/12; `npm test` harness 217/217, providers
  111/111, server 137/137 (13 files, includes 6 new browser-selection cases);
  `npm run test:security` 66/66; `npm run test:e2e` 46 assertions across 7
  scenarios + 34 settings assertions (browser element annotation scenario green).
- MCP: `/api/mcp` reports chrome-devtools (30 tools), memory (9), playwright
  (35) and sequential-thinking connected; postman, supabase and vercel are
  `needs_auth` (OAuth not completed by the user — expected); github reports
  `error: MCP secret not available in vault: github-token` (no token stored in
  the vault; not a code defect, resolve with `thevel vault set github-token`).
- Skills: `/api/catalog` discovers 559 skills; `/api/extensions` reports 3 agents,
  23 hook events, 0 hooks/commands installed (clean project state).
