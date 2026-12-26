# Harness specification index

One file per subsystem (Phase 1). Each spec must contain: behavior, data shapes, edge
cases, and "source of knowledge" lines citing only allowed sources (public docs,
public API docs, black-box observation of documented CLI behavior, permissively-licensed
open source). No text is derived from the Claude Code bundle. (`index.md` and
`cli-observation.md` — reference/evidence docs — are exempt from the per-spec
five-section template; all 16 subsystem specs satisfy it.)

| # | Spec file | Subsystem | Master-prompt section |
|---|---|---|---|
| 1 | `agent-loop.md` | agent loop, turns, batching, cancellation, retries | 7.1 |
| 2 | `tools.md` | 14 built-in tools + contracts | 7.2 |
| 3 | `permissions.md` | modes, rules, approval flow, path guard | 7.3 |
| 4 | `hooks.md` | 8 hook events, matchers, timeouts | 7.4 |
| 5 | `subagents.md` | Task tool, agent files, depth limits | 7.4 |
| 6 | `skills.md` | SKILL.md loading, progressive disclosure | 7.4 |
| 7 | `slash-commands.md` | builtin + custom commands | 7.4 |
| 8 | `mcp.md` | MCP client manager, tool bridging | 7.4 |
| 9 | `context-compaction.md` | budgets, summarization, trimming | 7.1 |
| 10 | `memory-files.md` | AGENTS.md/CLAUDE.md loading, @imports, /init | 7.1 |
| 11 | `sessions.md` | sessions, SQLite storage, checkpoints, todos, revert/fork | 6 |
| 12 | `plan-mode.md` | read-only plan agent, ExitPlanMode approval | 7.2, 7.3 |
| 13 | `providers.md` | adapter contract, registry, catalog, key validation | 8 |
| 14 | `api.md` | REST + SSE surface | 10 |
| 15 | `security.md` | key vault, redaction, hardening controls S1–S12 | 9, 13 |
| 16 | `opencode-ui.md` | OpenCode-style UI/UX, stream parts, composer | 11 |
| r | `cli-observation.md` | black-box CLI surface evidence (cited by other specs) | 5 |

(Status column concept: pending → in review → approved. Phase-1 files ship as drafts.)
All: **draft** as of Phase 1 write-out.
