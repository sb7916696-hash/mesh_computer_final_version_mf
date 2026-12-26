# Spec 16 — OpenCode-Style UI/UX

Status: draft (Phase 1) | Master prompt: §11 (frontend spec) | Owner: `packages/web/src/`

## Purpose

Define the web frontend's visual hierarchy, interaction grammar, and event wiring so the
UI *feels* like OpenCode: keyboard-first, dense, collapsible tool cards, inline diffs,
sticky composer with `/` and `@` popovers, mode pill, model switcher. Behavior is extracted
from authorized analysis of the OpenCode repo (MIT) — patterns only, zero code copied.

## Authorized analysis basis (patterns extracted, not copied)

From `pkg/opencode` (MIT) web components and core domain split (`session`, `permission`,
`tool`, `skill`, `instructions`, `mcp`): a **part-based message model** (message = ordered
parts: step-start / text / reasoning / file / tool), a **per-tool renderer registry**, a
single tool card that expands from one-line title to full detail, diff rows computed via
patch parsing with working-directory prefix stripped, diagnostics rendered inline,
and `data-component`/`data-slot` CSS hooks for styling/testing. These mechanics are
re-derived here and reimplemented as original React code.

## App shell layout (master §11.1)

```
┌──────────────┬──────────────────────────────────────────────┬──────────────┐
│ Rail 260px   │  Header: title · git badge · usage pill · $  │ Inspector    │
│ switcher     │──────────────────────────────────────────────│ 280px        │
│ + New (Ctrl+N│  Stream (virtualized, auto-scroll)           │ Todos live   │
│ Today/Yest…  │  user turns / thinking / tool cards /        │ Files &      │
│ spinner, fork│  approval cards (pinned low)                 │ checkpoints  │
│ Settings/MCP └──────────────────────────────────────────────┴──────────────┘
│              │ Composer (docked, sticky bottom)                          │
└──────────────┴───────────────────────────────────────────────────────────┘
```

- Rail: grouped session history (Today/Yesterday/Older), running-spinner, context menu
  (fork/delete), workspace switcher header, bottom Settings + MCP status.
- Header: inline-editable title, branch badge, **usage pill** (`42.1k / 200k · 21%`,
  click → compact, wired to `usage.updated`/`compaction.*`), running cost, revert button.

## Data Shapes (TypeScript/Zod) — stream rendering model (part-based — mirrors engine events 1:1)

```ts
// UI part = projection of canonical Block (spec 1) + streaming state
type Part =
  | { kind: "step-start" }                                   // turn/message boundary
  | { kind: "text"; delta: string; completed: boolean }      // message.delta
  | { kind: "reasoning"; delta: string; durationMs?: number } // thinking.delta ("Thought for 3.2s")
  | { kind: "file"; path: string; range?: [number, number] }  // file pills from @mentions
  | { kind: "tool"; call: ToolCallView };                    // spec below
interface ToolCallView { id; tool; state; title; durationMs?; output?; diff?; error?; parentId?; }
```

- SSERev mapping (spec 14): `message.started`→step-start part; `*.delta` append;
  `message.completed` close; `tool.*` drive the tool part state machine
  (`started→running→completed`; `input_delta` = "assembling input…" shimmer).
- Source order & precedence from OpenCode's behavior: **tool cards late-bound** — the card
  renders a stable one-line header as soon as `tool.started` arrives, content streams in;
  history hydration (spec 14 GET) renders the same composer as live.

## Execution Flow (event wiring)

1. SSE event (spec 14) → part factory: `message./turn.*` → text/reasoning/step-start parts;
   `tool.*` → tool-part state machine; `subagent.event` → nested timeline; `todos.updated` → inspector.
2. Hydration (`GET /api/sessions/:id`) renders through the SAME part factory — live and
   replayed streams are visually identical.
3. Permission/plan/question cards mount on `*.requested`, resolve via REST, close on `*.resolved`.

## Tool card UX (the signature pattern)

Collapsed = single line: `[icon] Edit  src/auth/login.ts  (+14 −3)  120ms  [status badge]`.
- Title = tool name + **primary target** (path / command head / URL), extracted
  per-tool (`tool-title.ts` renderers). Working-directory prefix stripped from paths.
- Footer: duration shown only when > 2000 ms (OpenCode threshold pattern); status badge:
  running (pulse) / done / denied / error.
- Expand (default collapsed; Successful result-driven expansion policy: expanded while
  running for `Bash`/`Task`, collapsed when done unless it errored).
- Expanded bodies per tool:
  - `Edit`/`MultiEdit`/`Write`: **unified/split diff** rows from parsePatch (hunk headers,
    +/- rows, context), syntax-highlighted; file pill jump link.
  - `Bash`: live ANSI terminal pane fed by `tool.output_delta`; Stop button kills via abort.
  - Read/Glob/Grep: content/count list w/ line hints.
  - WebFetch/WebSearch: domain + stripped markdown.
  - `Task` (subagent): **nested collapsible timeline** fed by `subagent.event` events.
  - Diagnostics (from PostToolUse hook context, spec 4): inline warning/block chips.
- Styling hooks: original `data-hs-tool`, `data-hs-part`, `data-hs-state` attributes
  (our own scheme, inspired-by-not-copied).

## Inline approval & plan cards (pinned above composer)

- `PermissionBanner` (spec 3 payload): tool, command/path, diff preview, rule
  explanation, keys `[Y]` allow once / `[A]` always (`suggestedRule` shown with edit) /
  `[N]` deny (optional feedback input). Cards stack; keyboard 1..n navigation.
- `PlanApprovalCard` (spec 12 payload): markdown plan (editable textarea with preview
  toggle), buttons `[Approve & Auto-Edit]` `[Approve & Ask]` `[Request Changes]`,
  versioned resubmission counter.
- Both states persist server-side → card re-renders after refresh (spec 11/14).

## Inspector (280px)

- Todos (real-time `todos.updated`): `[ ]` pending, `[●]` pulsing in_progress, `[✓]`
  struck completed; inline add/edit.
- Files & Checkpoints tab: cumulative modified files (from checkpoint manifests,
  spec 11), 1-click diff view, `Revert` per checkpoint (`GET` hydration lists them).

## Composer (bottom docked)

- Multi-line auto-size textarea; `Enter` send, `Shift+Enter` newline, `Esc Esc` abort
  running turn, `Tab` cycles mode pill `Build ↔ Plan ↔ Explore`.
- `/` popover: fuzzy filter over `GET /api/catalog` commands (builtin + custom + MCP),
  description + arg hints; recent-first.
- `@` popover: fuzzy file/folder search (`/api/workspace/files?q=`) → attach file pills
  `@src/index.ts:10-50`; drag-drop/paste thumbnails (PNG/JPEG/WebP → spec 1 image blocks).
- Control strip inside composer: mode pill (custom `.harness/agents/*` selectable),
  model picker (`Ctrl+M`; grouped by provider, capability icons tools/vision/thinking,
  `$ / 1M` pricing from spec 13 catalog), permission-mode toggle
  (`Ask · Auto-Edit · Plan · Bypass⚠` — bypass styled as destructive per S9).

## Aesthetics (OpenCode-modeled, original CSS)

Zinc/slate dark-light high-contrast pairs; crisp 1px borders; monospaced for tool title
metadata and code; hybrid sans for prose; compact 24px row density in stream; subtle 2px
radius; reduced-motion variants honored (`prefers-reduced-motion`). Density toggle
(compact/comfortable) in settings.

## Edge Cases & Failure Modes

- SSE drop mid-delta → reconnect with Last-Event-ID; parts heal from `tool.running`/
  snapshot events (spec 14 resync); no half-rendered JSON (parts parse incrementally and
  tolerate missing tails).
- Long single line (minified JSON tool input) → clamp 2 lines, truncate with ellipsis,
  full view on expand.
- 10,000+ part session → virtualized list; expand state kept per part id.
- Two permission cards + plan card simultaneously → stack, oldest top; flatten on resolve.
- Non-streaming providers late delta semantics: fall back to `message.completed` render.
- Dark/light: tokens defined once (CSS vars), no component-level color literals.
- Accessibility: all popover/item commands reachable, focus-trapped popovers diffable,
  `aria-live="polite"` stream region (reduced-motion shrinks announcements).

## Authorized Sources

- OpenCode repo (MIT), behavioral pattern extraction only — `packages/web/src/components/share/part.tsx`
  (part model, tool switch, MIN_DURATION threshold), `content-diff.tsx` (patch-row diff),
  content renderers, and `packages/core/src` domain layout. No code copied; concepts
  re-derived and re-authored (clean-room rule, master §1.2).
- Master prompt §11.1–§11.2 (layout/composer requirements).
- Public OpenCode docs site for agent/mode terminology.
