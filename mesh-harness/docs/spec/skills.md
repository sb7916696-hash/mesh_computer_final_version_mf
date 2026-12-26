# Spec 6 — Skills

Status: draft (Phase 1) | Master prompt: §5/§7.4 | Owner: `packages/harness/src/skills/`

## Purpose

Directory-based reusable instruction packages. A compact skill catalog (id + name +
description only) rides in the system prompt; the full `SKILL.md` body loads on demand
via the `Skill` tool (progressive disclosure — keeps base context small).

## Discovery

Scanned at session start (and on `/clear`/refresh):

```
%USERPROFILE%\.harness\skills\<id>\SKILL.md       (user)
<workspace>\.harness\skills\<id>\SKILL.md        (project)
<workspace>\.claude\skills\<id>\SKILL.md         (read-compatibility)
```

- id = directory name (case-sensitive, kebab-case recommended).
- Hidden dirs and `node_modules` skipped; search depth ≤ 6.
- Source order = priority (project > user? **project deeper dir wins for duplicate ids**, same as sources-registered-later rule in OpenCode docs — decision: project overrides user).

## Data Shapes

```ts
interface SkillHeader { id: string; name: string; description: string; }  // catalog row
interface SkillBody  { id: string; name: string; baseDir: string;
                       markdown: string;             // full body sans frontmatter
                       files: string[];              // ≤ 10 supporting paths sample
                       autoinvoke?: boolean; }       // frontmatter flag
```

## Frontmatter

```markdown
---
name: Test Skill
description: Loads fixtures and runs the parity harness
metadata:
  harness/autoinvoke: false      # true (default): model may self-invoke Skill tool
---
```

- Missing `description` → skill NOT advertised (still loadable explicitly).
- `autoinvoke: false` → excluded from model's available list; explicit `@id` mention
  still loads.

## System prompt injection

A compact catalog block (XML/Markdown) lists each skill as
`<skill name="…" description="…"/>` — **description text only**. Guidance sentence:
"When a user task matches a skill description, invoke the Skill tool with its exact id."

## Execution Flow — Skill tool invocation

1. Select definition by id (exact, case-sensitive).
2. Read `SKILL.md`, strip frontmatter → body replaces nothing; it is appended as a
   dedicated context block, plus `baseDir` and ≤ 10 resource file paths so the model can
   `Read` them if the skill instructions say so.
3. Supporting files are NOT auto-loaded.

## Edge Cases & Failure Modes

- Duplicate id across sources → later-registered source wins (deterministic).
- SKILL.md unreadable → skipped with warning.
- default incompatibility (plain `.md` files at skills root are also valid single-file
  skills: `skills/review.md` → id `review`) — supported like OpenCode's model.
- Very large bodies (> 50kB) → hard-truncate with boundary notice appended.
- Skill invoking Skill (nested) → allowed max depth 1 inline (body just loaded).

## Authorized Sources

- Public agentskills.io / opencode skill docs (fetched earlier for discovery/precedence semantics).
- Master prompt §7.4 skill loader requirements.
