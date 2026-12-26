# Reference — Black-Box CLI Observation

Status: draft (Phase 1) | Role: evidence file cited by other specs | Method: **help text only**

## Purpose

Record the documented CLI surface observed black-box from `claude --help` (2026-10-25) so
other specs can cite concrete, publicly visible behavior instead of folklore. This file
contains **only** help text and public-docs facts. Nothing here is derived from decompiling
the `@anthropic-ai/claude-code` bundle (clean-room rule, master §1.2).

## Method

- `claude --help` run directly; stdout captured verbatim during Phase 1.
- Sub-observations recorded only where behavior is documented in public docs or visible in
  help text. No network probing of proprietary endpoints; no binary analysis.

## Captured surface (relevant to Harness Studio specs)

| Observation | Informs |
|---|---|
| Modes: `--permission-mode acceptEdits \| auto \| bypassPermissions \| manual \| dontAsk \| plan` | spec 3 (we ship 4 modes: `default`, `acceptEdits`, `plan`, `bypass`; documented mapping `auto`/`manual`/`dontAsk` ≈ `default`-family semantics) |
| Tool rule grammar: `--allowedTools "Bash(git *) Edit"` — comma/space list of `ToolName` or `ToolName(specifier)` patterns | spec 3 rule grammar |
| `--disallowedTools` (deny counterpart) | spec 3 eval-order (deny first) |
| `--add-dir <directories...>` — additional allowed working directories | spec 3 workspace path guard (multi-root) |
| `--agent <agent>` / `--agents <json-or-file>` — JSON object mapping `{ name → { description, prompt } }` or a `.json` file path | spec 5 subagent file format compatibility |
| `--output-format stream-json` (with `--print`) — streaming NDJSON assistant turns/messages | spec 1 event model |
| `--include-partial-messages` — emit delta-class events during streaming | spec 1 `tool_call.delta` granularity |
| `--autocompact` flag exists as an explicit toggle | spec 9 auto-compaction trigger |
| Turn/step budget-style flags (max turns bound) | spec 1 `maxTurns: 50` default |
| `--mcp-config <file-or-json>` — MCP server config JSON object or file path | spec 8 server config compatibility |
| `--allow-dangerously-skip-permissions` — documented as sandbox-only, not default | spec 3 `bypass` gate (S9: explicit opt-in + banner) |
| Help lists slash-adjacent commands (`/help`) and exit-code conventions in public docs | spec 7 command surface |
| Memory files (`CLAUDE.md`/`AGENTS.md`) + `@path` imports are documented publicly | spec 10 loader/injection semantics |
| Hooks: stdin JSON payload, `exit 0` parse stdout, `exit 2` = block + stderr→model, other ≠0 = warning — documented in public hooks reference (fetched copy at tool-output ID `tool_17113681d001Q8QNjBbbycxAV5`) | spec 4 |

## Explicitly NOT captured / out of scope

- No internal prompt text, system prompt strings, tool descriptions, or bundle internals —
  by rule these are off-limits and every built-in tool description/system prompt in
  Harness Studio is written from scratch (specs 1, 2).
- No network calls to upstream LLM endpoints replayed; provider wire formats come from
  public API docs only (spec 13).

## Authorized Sources

- Direct black-box `claude --help` observation of the locally installed binary (documented,
  user-visible surface — master §1.2 allows this explicitly).
- Public documentation: code.claude.com docs pages (hooks reference fetched in full,
  2026-10-25; permission/mode/memory pages consulted).
