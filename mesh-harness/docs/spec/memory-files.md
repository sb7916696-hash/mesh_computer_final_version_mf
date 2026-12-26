# Spec 10 — Memory Files (AGENTS.md / CLAUDE.md)

Status: draft (Phase 1) | Master prompt: §5/§7.1 (context assembly) | Owner: `packages/harness/src/context/memory-files.ts`

## Purpose

Load hierarchical project memory (AGENTS.md with CLAUDE.md read-compatibility) into the
system prompt at session start, including `@path` imports, with strict size and loop
bounds so a bad memory file cannot explode context.

## Data Shapes (TypeScript/Zod)

```ts
interface MemoryFile { path: string; text: string; imports: string[]; expanded: string; }
```

## Discovery & precedence (all exist → concatenated in order)

```
<workspace>\AGENTS.md            >   <workspace>\CLAUDE.md (if no AGENTS.md)
```

- Only root-level memory file loads by default (documented, simple) — nested per-dir
  loading considered a non-goal v1 (recorded).
- `/memory` command opens the resolved file for editing; `/init` creates a starter
  AGENTS.md (original template text written by us).

## Import expansion

- Syntax: lines beginning `@path/rel` inside the memory file import another text file
  (mapping the documented Claude-Code-style import mechanism to our engine).
- Loop & depth: depth ≤ 5; each file ≤ 100 kB; total imports ≤ 20 files; missing file →
  omit + warning comment `<!-- import-not-found: path -->`.
- Relative paths resolve against the memory file's directory.

## Execution Flow — injection (turn assembly)

Memory (final expanded text ≤ 150 kB, truncate boundary notice) is placed as a dedicated
system section AFTER mode instructions and BEFORE tool schemas; equivalent sections:
1. identity/modes, 2. memory, 3. env metadata, 4. skills catalog, 5. tool list.

## Edge Cases & Failure Modes

- Huge import graph → truncation with visible boundary comment; loop detected by visited
  set — cycle broken with comment.
- CLAUDE.md-only legacy project → loaded transparently (continuity test via parity suite).
- File changed mid-session → `ConfigChange`-style reload triggered by file watcher
  (best-effort; applied next turn).
- Import line inside fenced code block (``` @path ```) → NOT treated as import.
- Case-mismatched paths on Windows resolve case-insensitively (platform-aware realpath).

## Authorized Sources

- Public claude-code memory docs (CLAUDE.md and `@import` semantics documented publicly) + black-box observation (project AGENTS.md/`--add-dir` flags in CLI help) — src: permit docs cited in cli-observation.md.
- Master prompt §7.1 memory loader requirements.
