# Spec 14 — HTTP REST & SSE API

Status: draft (Phase 1) | Master prompt: §10.1 (REST), §10.2 (SSE) | Owner: `packages/server/src/routes/` + `hub/`

## Purpose

The single control surface between UI/CLI and the harness engine: REST for commands and
hydration, SSE for live events with guaranteed replay. Localhost-bound by default; every
route zod-validated; engine-driven (the server holds no business logic beyond transport).

## Binding & validation (master §10 preamble)

- Fastify on `127.0.0.1:4747` by default. `--host` opt-in requires an auth token
  (`Authorization: Bearer <token>` header required on every `/api/*` route when bound
  non-loopback). Origin/Host verification always on (S7, spec 15).
- All params/bodies zod-validated (`packages/shared` DTOs are the same schemas).
- Errors: `{ error: { code, message, details? } }`; validation → 400, unknown session →
  404, conflict (busy turn) → 409, accepted-async → 202.

## Data Shapes (TypeScript/Zod)

```ts
// packages/shared DTOs are the single source of truth for these bodies (zod):
interface SubmitMessageBody { content: string; attachments?: Attachment[];
  modeOverride?: "default"|"acceptEdits"|"plan"|"bypass"; }
interface PermissionResolutionBody { decision: "allow_once"|"allow_session"|"allow_project"|"deny";
  updatedInput?: unknown; feedback?: string; }
interface QuestionResolutionBody { answers?: Record<string, string|string[]>; approved?: boolean;
  editedPlan?: string; nextMode?: "default"|"acceptEdits"; }
```

## Execution Flow (turn submission lifecycle)

1. `POST …/messages` zod-validates → runtime manager creates turn → `202 { turnId }`.
2. Engine emits harness runtime events (spec 1) → hub stamps monotonic `id:` → SSE emit.
3. Suspensions (permission / AskUser / plan approval) park the turn; REST resolution resumes it.
4. Turn end persists final state; later SSE subscribers replay from the SQLite event log.

## REST endpoints

| Method & Path | Purpose |
|---|---|
| `GET /api/health` | version, active workspace, keyring backend status, `rg` status |
| `GET /api/workspace` / `PUT /api/workspace` | get/switch active cwd, git branch, detected AGENTS.md/CLAUDE.md |
| `GET /api/workspace/files?q=…` | fuzzy file & symbol search for `@` mention autocomplete |
| `GET /api/sessions` | session rows for workspace (id/title/mode/model/updatedAt/tokens/cost) |
| `POST /api/sessions` | create `{ workspacePath, title?, mode?, providerId?, modelId?, agentName? }` |
| `GET /api/sessions/:id` | full hydration: metadata, canonical messages, tool calls, todos, pending approvals, checkpoints, usage |
| `PATCH /api/sessions/:id` | rename, switch mode (`default`/`acceptEdits`/`plan`/`bypass`), change provider/model/agent |
| `DELETE /api/sessions/:id` | delete session + cleanup checkpoint blobs |
| `POST /api/sessions/:id/fork` | fork from `{ fromMessageId }` into a new session (spec 11) |
| `POST /api/sessions/:id/messages` | submit prompt/slash command `{ content, attachments? (pills, images), modeOverride? }` → async turn, returns `{ turnId }` (202) |
| `POST /api/sessions/:id/uploads?name=…&type=file\|image` | copy one system file (raw `application/octet-stream`, 25 MiB max) into `<workspace>/.harness/uploads/<sessionId>/`, returns `{ name, path, size, type }` (201) |
| `DELETE /api/sessions/:id/uploads/:name` | remove one uploaded file from the session folder |
| `POST /api/browser/select` | inspect the element at `{ x, y }` in the shared 1280×800 page; returns its selector, tag/text, rect and a computed-style subset, and outlines it for the next screenshot |
| `DELETE /api/browser/selection` | remove that outline without changing the page |
| `POST /api/sessions/:id/abort` | cancel active turn immediately (`turn.aborted` follows) |
| `POST /api/sessions/:id/background` | move running Bash commands to the background, a subagent's included → `{ moved }`; the run carries on |
| `POST /api/sessions/:id/send-now` | have queued messages read now: a running command moves to the background and they're read in the same run, otherwise the run is interrupted and they go next → `{ moved, interrupted }`. Nothing happens without a queued message |
| `POST /api/sessions/:id/compact` | manual compaction `{ focusInstructions? }` (spec 9) |
| `POST /api/sessions/:id/revert` | revert to `{ checkpointId }` (spec 11 semantics) |
| `POST /api/permissions/:requestId` | resolve approval `{ decision: allow_once|allow_session|allow_project|deny, updatedInput?, feedback? }` |
| `POST /api/questions/:questionId` | resolve AskUser **or** plan approval `{ answers?, approved?, editedPlan?, nextMode? }` (spec 12) |
| `GET /api/providers` | providers list: status, key hint, `ModelInfo[]` (spec 13) |
| `POST /api/providers/:id/test` | live connection test via vault key |
| `POST /api/providers/custom` | add/update custom OpenAI-compatible profile |
| `GET|POST /api/vault/keys`, `DELETE /api/vault/keys/:keyId` | masked list, write secret, delete (spec 15 — hints only, never raw) |
| `GET|POST /api/mcp`, `DELETE /api/mcp/:name`, `POST /api/mcp/:name/restart` | MCP server CRUD, live status/tools |
| `GET /api/catalog` | combined slash commands, subagents, skills, permission rules (UI menus) |
| `GET|PUT /api/settings` | user/project `.harness/settings.json` read/update |

## SSE stream — `GET /api/sessions/:id/events`

- Monotonic sequence numbers (`id:` field). Replay from in-memory ring buffer + SQLite
  event log on `Last-Event-ID` header → browser refresh mid-turn never drops tokens.
- `event:` names (exact catalog, master §10.2):
  `session.updated`, `turn.started|completed|aborted|error`,
  `message.started|thinking.delta|message.delta|completed`,
  `tool.started|input_delta|running|output_delta|completed` (output_delta = live Bash stdout),
  `subagent.event` (nested, keyed by `parentToolCallId`, spec 5),
  `permission.requested|resolved`, `question.requested`, `plan.requested`,
  `todos.updated`, `checkpoint.created`, `compaction.started|completed`,
  `usage.updated`, `heartbeat` (15 s).
- New subscriber (no Last-Event-ID) → current state snapshot events first
  (`session.updated`, todos, streaming-state markers) then live tail.
- Payloads are camelCase JSON matching `packages/shared` schemas; thinking/redaction rules
  from spec 15 apply server-side before emission.

## Edge Cases & Failure Modes

- A `messages` submit during a run is queued → `202 { turnId, queued: true }`. A message is read between the run's steps; a slash command waits for the run to end, and one nothing would run is refused with 400.
- Replay requested with older-than-trimmed Last-Event-ID → SSE `resync` event + full
  re-hydration hint (clientrefetches /api/sessions/:id), never silent gap.
- Disconnect mid-turn: turns continue server-side; `POST abort` is the only cancel path.
- `PATCH` mode change while turn running → applies next turn; current turn keeps its mode.
- `PUT /api/workspace` with in-flight sessions → 409 unless all sessions idle.
- SSE backpressure: per-session buffer of last 10,000 events; beyond that resync semantics.
- Auth-token mode: unauthorized requests get 401 with RFC 6750-style error; rate-limited
  brute-force guard (simple IP+token delay).

## Authorized Sources

- Master prompt §10.1 endpoint table + §10.2 event catalog (requirements/design).
- HTML5 SSE spec ( WHATWG: Last-Event-ID reconnection, `event:`/`id:`/`retry:` fields ) — public.
- Fastify public docs (route registration, hooks for origin verification).
