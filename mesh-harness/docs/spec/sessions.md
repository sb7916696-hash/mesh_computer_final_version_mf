# Spec 11 — Sessions, Storage, Checkpoints & Todos

Status: draft (Phase 1) | Master prompt: §5/§6 (runtime data paths) | Owner: `packages/harness/src/sessions/`

## Purpose

Persist sessions, canonical messages, tool calls, todos, checkpoints, and usage in
SQLite (WAL) under `%APPDATA%\HarnessStudio\harness.db`; snapshot per-turn file state
under `checkpoints\`; support fork/resume/revert.

## Data Shapes (TypeScript/Zod) — SQLite schema (v1)

```sql
sessions(id TEXT PK, workspace TEXT, title TEXT, mode TEXT, provider_id TEXT, model_id TEXT,
         agent_name TEXT, created_at INTEGER, updated_at INTEGER, history_compacted_up_to INTEGER,
         meta_json TEXT)
messages(id TEXT PK, session_id TEXT FK, role TEXT CHECK(role IN ('user','assistant','system')),
         created_at INTEGER, seq INTEGER, blocks_json TEXT)              -- canonical Block[]
tool_calls(id TEXT PK /*=toolUseId*/, session_id TEXT, parent_tool_call_id TEXT NULL,
           message_id TEXT FK, tool TEXT, name_args_json TEXT, state TEXT,
           started_at INTEGER, finished_at INTEGER, error TEXT NULL, output_json TEXT NULL)
todos(session_id TEXT, id TEXT, content TEXT, status TEXT, priority TEXT, seq INTEGER,
      PRIMARY KEY(session_id, id))
checkpoints(session_id TEXT, ckpt_id TEXT, turn_id TEXT, manifest_json TEXT, created_at INTEGER,
            PRIMARY KEY(session_id, ckpt_id))                            -- manifest = file hash list
usage(session_id TEXT, message_id TEXT, provider_id TEXT, model_id TEXT, input_tokens INTEGER,
      output_tokens INTEGER, cost_usd REAL NULL, created_at INTEGER)
permissions_log(session_id TEXT, request_id TEXT, tool_call_id TEXT, tool TEXT, decision TEXT,
                rule TEXT NULL, feedback TEXT NULL, created_at INTEGER)
sessions_fts / messages_fts (FTS5 search, optional v1 later)
```

- WAL mode, `PRAGMA foreign_keys=ON`; all writes transactional.
- Content-addressed checkpoint snapshots:
  `checkpoints\<sessionId>\<ckptId>\<sha256[:2]>\<sha256>` + manifest `{path → sha256}`
  in row. Files unchanged across turns are deduped (same blob).

## Execution Flow — turn flow hooks into storage

- messages appended as blocks finalize; tool_calls upserted through state transitions
  (`created→ready→running→done|failed|cancelled`) so the UI can hydrate mid-turn.
- `todos.updated` → `todos` table replaced per sessionId (TodoWrite transaction).
- checkpoint manifests recorded BEFORE execution of each mutating call (spec 1 step 6).

## Revert (`POST /api/sessions/:id/revert { checkpointId }`)

1. Load manifest; for each path: restore exact bytes from blob store (verify hash);
   path deleted-in-snapshot-but-exists-now → delete; parent missing → recreate dirs.
2. Conversation: truncate messages AFTER the checkpointed message pointer (history
   **fork** semantics: rather than destroying, write a `reverts-from` marker and start a
   new branch tail; UI presents as "rewind"), so audit trail survives.
3. In-flight session runtime must be idle or aborted before revert (gate).

## Fork

`POST /api/sessions/:id/fork { fromMessageId }` → copy rows up to message into a NEW
session (new id) referencing source; runtime histories independent afterwards.

## Todos

State machine: `pending → in_progress → completed`; validation: exactly ≤ 1
`in_progress` warning (not block); delete = omit id; reorder = seq arrays.
Emit `todos.updated` on every write plus heartbeat state to late SSE subscribers.

## Edge Cases & Failure Modes

- DB busy on concurrent access → `busy_timeout` 5 s + retry; single-writer process rule.
- Crash mid-turn → on next hydration reconcile tool_calls in `running` states to
  `failed(reason="server restarted")`; dangling `tool_use` in last assistant message gets
  synthetic `tool_result` (history integrity invariant).
- Two sessions same path roots → checkpoints keyed by sessionId (isolation).
- Disk full → transactional rollbacks; UI error surfaced; abort turn cleanly (spec 1).
- Large blobs (> 50 MB file) → refuse checkpointing that file with meta note (S11 align).
- Malformed blocks_json on load → quarantine column `meta_json.recovered=true`, skip
  message from runtime history, visible in inspector.

## Authorized Sources

- SQLite WAL/FTS5 public docs (sqlite.org); master prompt §6 runtime layout (design).
- API surface from master prompt §10.1 (endpoints own shapes; also spec 14 api.md).
