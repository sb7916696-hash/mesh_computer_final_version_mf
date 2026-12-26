/**
 * SQLite session store (spec 11): sessions, canonical messages, tool_calls,
 * todos, checkpoints, usage, permissions_log. WAL mode, transactional writes,
 * busy retry. Db path is injectable (tests use temp files; production
 * `%APPDATA%\HarnessStudio\harness.db`).
 */
import path from "node:path";
import fs from "node:fs";
import { defaultDataDir } from "../global-home.js";
import Database from "better-sqlite3";

export type ToolCallState = "created" | "ready" | "running" | "done" | "failed" | "cancelled";
export type TodoStatus = "pending" | "in_progress" | "completed";

export interface TodoItem {
  id: string;
  content: string;
  status: TodoStatus;
  priority: "high" | "medium" | "low";
  seq: number;
}

/** Default production db path (env override for tests/isolation). */
export function defaultDbPath(): string {
  return path.join(defaultDataDir(), "harness.db");
}

const SCHEMA = `
CREATE TABLE IF NOT EXISTS sessions(
  id TEXT PRIMARY KEY,
  workspace TEXT NOT NULL,
  title TEXT,
  mode TEXT,
  provider_id TEXT,
  model_id TEXT,
  agent_name TEXT,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  history_compacted_up_to INTEGER NOT NULL DEFAULT 0,
  meta_json TEXT
);
CREATE TABLE IF NOT EXISTS messages(
  id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL REFERENCES sessions(id),
  role TEXT NOT NULL CHECK(role IN ('user','assistant','system')),
  created_at INTEGER NOT NULL,
  seq INTEGER NOT NULL,
  blocks_json TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS tool_calls(
  id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL REFERENCES sessions(id),
  parent_tool_call_id TEXT,
  message_id TEXT,
  tool TEXT NOT NULL,
  name_args_json TEXT,
  state TEXT NOT NULL,
  started_at INTEGER,
  finished_at INTEGER,
  error TEXT,
  output_json TEXT
);
CREATE TABLE IF NOT EXISTS todos(
  session_id TEXT NOT NULL REFERENCES sessions(id),
  id TEXT NOT NULL,
  content TEXT NOT NULL,
  status TEXT NOT NULL,
  priority TEXT NOT NULL,
  seq INTEGER NOT NULL,
  PRIMARY KEY(session_id, id)
);
CREATE TABLE IF NOT EXISTS checkpoints(
  session_id TEXT NOT NULL REFERENCES sessions(id),
  ckpt_id TEXT NOT NULL,
  turn_id TEXT,
  manifest_json TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY(session_id, ckpt_id)
);
CREATE TABLE IF NOT EXISTS usage(
  session_id TEXT NOT NULL REFERENCES sessions(id),
  message_id TEXT,
  provider_id TEXT,
  model_id TEXT,
  input_tokens INTEGER,
  output_tokens INTEGER,
  cost_usd REAL,
  created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS permissions_log(
  session_id TEXT NOT NULL REFERENCES sessions(id),
  request_id TEXT NOT NULL,
  tool_call_id TEXT,
  tool TEXT,
  decision TEXT,
  rule TEXT,
  feedback TEXT,
  created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS sse_events(
  session_id TEXT NOT NULL,
  id INTEGER NOT NULL,
  event_type TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY(session_id, id)
);
CREATE INDEX IF NOT EXISTS idx_sse_events_session_id ON sse_events(session_id, id);
CREATE TABLE IF NOT EXISTS invocations(
  id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL,
  turn_index INTEGER,
  attempt INTEGER NOT NULL,
  provider_id TEXT,
  app_id TEXT,
  model_id TEXT,
  transport TEXT,
  model_source TEXT,
  started_at INTEGER NOT NULL,
  first_output_ms INTEGER,
  duration_ms INTEGER NOT NULL,
  input_tokens INTEGER,
  output_tokens INTEGER,
  usage_source TEXT NOT NULL,
  estimated_input_tokens INTEGER,
  success INTEGER NOT NULL,
  error_kind TEXT,
  error TEXT
);
CREATE INDEX IF NOT EXISTS idx_invocations_session ON invocations(session_id, started_at);
CREATE TABLE IF NOT EXISTS handoffs(
  id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL,
  task_id TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  reason TEXT,
  handoff_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_handoffs_session ON handoffs(session_id, created_at);
`;

/** One model invocation: what was called, how it went, and its tokens as reported (or unknown). */
export interface InvocationRow {
  id: string;
  sessionId: string;
  turnIndex?: number;
  /** 0 for the first try of a step; higher for retries and for the next model after a failure. */
  attempt: number;
  providerId?: string;
  /** The app that answered: a provider, or a CLI agent behind the router. */
  appId?: string;
  modelId?: string;
  transport?: string;
  /** "reported" when the app said which model answered; "requested" when it is only the one asked for. */
  modelSource?: string;
  startedAt: number;
  /** Time to the first text, thinking or tool call. */
  firstOutputMs?: number;
  durationMs: number;
  /** As reported; absent (NULL) when not reported. Never zero for unknown. */
  inputTokens?: number;
  outputTokens?: number;
  usageSource: "provider" | "agent_report" | "estimated" | "unknown";
  /** THE-VEL's own estimate of what it sent, kept apart from the reported count. */
  estimatedInputTokens?: number;
  success: boolean;
  errorKind?: string;
  error?: string;
}

export interface SessionRow {
  id: string;
  workspace: string;
  title?: string;
  mode?: string;
  provider_id?: string;
  model_id?: string;
  agent_name?: string | null;
  created_at: number;
  updated_at: number;
  history_compacted_up_to: number;
  meta_json?: string;
}

export class SessionStore {
  private db: Database.Database;
  private readonly retryMs = 250;
  private readonly retryMax = 5;
  /** file path this store was opened from (":memory:" for in-memory stores) */
  readonly dbPath: string;

  constructor(dbPath: string | Database.Database) {
    this.dbPath = typeof dbPath === "string" ? dbPath : ":memory:";
    if (typeof dbPath === "string") {
      if (dbPath !== ":memory:" && dbPath !== "") {
        const dir = path.dirname(dbPath);
        try { fs.mkdirSync(dir, { recursive: true }); } catch { /* concurrent create */ }
      }
      this.db = new Database(dbPath);
    } else {
      this.db = dbPath as Database.Database;
    }
    this.db.pragma("journal_mode = WAL");
    this.db.pragma("foreign_keys = ON");
    this.db.pragma("busy_timeout = 5000");
    this.db.exec(SCHEMA);
    this.migrateUsage();
  }

  /**
   * Usage rows are keyed by the model call they belong to and say who really answered: one row
   * per call, never twice (2026-11-07: one call's 388,037 tokens were stored twice), and never
   * just "router/auto".
   */
  private migrateUsage(): void {
    // Each message keeps its metadata, such as the app and model that really answered it.
    const msgCols = new Set((this.db.prepare("PRAGMA table_info(messages)").all() as Array<{ name: string }>).map((c) => c.name));
    if (!msgCols.has("meta_json")) this.db.exec("ALTER TABLE messages ADD COLUMN meta_json TEXT");
    const have = new Set((this.db.prepare("PRAGMA table_info(usage)").all() as Array<{ name: string }>).map((c) => c.name));
    for (const [col, type] of [["call_id", "TEXT"], ["app_id", "TEXT"], ["transport", "TEXT"], ["source", "TEXT"], ["note", "TEXT"]] as const) {
      if (!have.has(col)) this.db.exec("ALTER TABLE usage ADD COLUMN " + col + " " + type);
    }
    this.db.exec("CREATE UNIQUE INDEX IF NOT EXISTS usage_call_id ON usage(call_id) WHERE call_id IS NOT NULL");
  }

  /**
   * One model call's tokens, as the provider or agent reported them in a structured field. A call
   * id already stored is ignored, so a call can't be counted twice.
   */
  recordUsageCall(sessionId: string, fields: { call_id: string; app_id: string; model_id: string | null; transport: string; provider_id?: string; input_tokens: number; output_tokens: number; source: string; note?: string }): boolean {
    const res = this.write<{ changes: number }>(
      this.db.prepare("INSERT OR IGNORE INTO usage(session_id, call_id, app_id, provider_id, model_id, transport, input_tokens, output_tokens, source, note, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"),
      [sessionId, fields.call_id, fields.app_id, fields.provider_id ?? fields.app_id, fields.model_id, fields.transport, fields.input_tokens, fields.output_tokens, fields.source, fields.note ?? null, Date.now()],
    );
    return res.changes > 0;
  }

  /**
   * One model invocation, successful or not (the invocation ledger). Token counts are NULL when the
   * provider or agent didn't report them: an unknown count is never stored as zero.
   */
  recordInvocation(row: InvocationRow): void {
    this.write(
      this.db.prepare("INSERT OR IGNORE INTO invocations(id, session_id, turn_index, attempt, provider_id, app_id, model_id, transport, model_source, started_at, first_output_ms, duration_ms, input_tokens, output_tokens, usage_source, estimated_input_tokens, success, error_kind, error) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"),
      [row.id, row.sessionId, row.turnIndex ?? null, row.attempt, row.providerId ?? null, row.appId ?? null, row.modelId ?? null, row.transport ?? null, row.modelSource ?? null, row.startedAt, row.firstOutputMs ?? null, row.durationMs, row.inputTokens ?? null, row.outputTokens ?? null, row.usageSource, row.estimatedInputTokens ?? null, row.success ? 1 : 0, row.errorKind ?? null, row.error?.slice(0, 500) ?? null],
    );
  }

  /** Saves a task handoff (context/handoff.ts) before the model changes. */
  saveHandoff(handoff: { taskId: string; sessionId: string; createdAt: number; reason: string }): string {
    const id = "handoff-" + crypto.randomUUID();
    this.write(this.db.prepare("INSERT INTO handoffs(id, session_id, task_id, created_at, reason, handoff_json) VALUES (?, ?, ?, ?, ?, ?)"), [id, handoff.sessionId, handoff.taskId, handoff.createdAt, handoff.reason.slice(0, 300), JSON.stringify(handoff)]);
    return id;
  }

  /** Handoffs, newest first. */
  listHandoffs(sessionId?: string, limit = 50): Array<{ id: string; handoff: unknown }> {
    const rows = (sessionId !== undefined
      ? this.db.prepare("SELECT id, handoff_json FROM handoffs WHERE session_id = ? ORDER BY created_at DESC LIMIT ?").all(sessionId, limit)
      : this.db.prepare("SELECT id, handoff_json FROM handoffs ORDER BY created_at DESC LIMIT ?").all(limit)) as Array<{ id: string; handoff_json: string }>;
    return rows.map((r) => ({ id: r.id, handoff: JSON.parse(r.handoff_json) as unknown }));
  }

  /**
   * Tokens providers and agents reported since a time (the user's daily limit), and how many calls
   * reported none. A call with no reported count adds nothing here and is counted as unknown.
   */
  sumTokensSince(since: number): { tokens: number; unknownCalls: number } {
    const row = this.db.prepare("SELECT COALESCE(SUM(COALESCE(input_tokens, 0) + COALESCE(output_tokens, 0)), 0) AS tokens, COALESCE(SUM(CASE WHEN usage_source = 'unknown' AND success = 1 THEN 1 ELSE 0 END), 0) AS unknown_calls FROM invocations WHERE started_at >= ?").get(since) as { tokens: number; unknown_calls: number };
    return { tokens: row.tokens, unknownCalls: row.unknown_calls };
  }

  /** The newest invocations first, for one session or all of them. */
  listInvocations(opts: { sessionId?: string; limit?: number } = {}): InvocationRow[] {
    const limit = Math.max(1, Math.min(opts.limit ?? 200, 5_000));
    const rows = (opts.sessionId !== undefined
      ? this.db.prepare("SELECT * FROM invocations WHERE session_id = ? ORDER BY started_at DESC LIMIT ?").all(opts.sessionId, limit)
      : this.db.prepare("SELECT * FROM invocations ORDER BY started_at DESC LIMIT ?").all(limit)) as Array<Record<string, unknown>>;
    return rows.map((r) => ({
      id: String(r.id), sessionId: String(r.session_id), turnIndex: (r.turn_index as number | null) ?? undefined, attempt: Number(r.attempt),
      providerId: (r.provider_id as string | null) ?? undefined, appId: (r.app_id as string | null) ?? undefined, modelId: (r.model_id as string | null) ?? undefined,
      transport: (r.transport as string | null) ?? undefined, modelSource: (r.model_source as string | null) ?? undefined,
      startedAt: Number(r.started_at), firstOutputMs: (r.first_output_ms as number | null) ?? undefined, durationMs: Number(r.duration_ms),
      inputTokens: (r.input_tokens as number | null) ?? undefined, outputTokens: (r.output_tokens as number | null) ?? undefined,
      usageSource: String(r.usage_source) as InvocationRow["usageSource"], estimatedInputTokens: (r.estimated_input_tokens as number | null) ?? undefined,
      success: r.success === 1, errorKind: (r.error_kind as string | null) ?? undefined, error: (r.error as string | null) ?? undefined,
    }));
  }

  /** All writes go through retry-on-busy (single writer + server readers). */
  private write<T>(stmt: Database.Statement, args: unknown[]): T {
    let lastErr: unknown;
    for (let i = 0; i < this.retryMax; i++) {
      try {
        return stmt.run(...args as never[]) as unknown as T;
      } catch (e) {
        lastErr = e;
        if (String((e as Error).message).toLowerCase().includes("busy") || String((e as Error).message).toUpperCase().includes("SQLITE_BUSY")) {
          spin(this.retryMs * (i + 1));
          continue;
        }
        throw e;
      }
    }
    throw lastErr;
  }

  createSession(row: Omit<SessionRow, "created_at" | "updated_at" | "history_compacted_up_to"> & {
    created_at?: number;
    history_compacted_up_to?: number;
    updated_at?: number;
  }): SessionRow {
    const now = Date.now();
    const data = {
      updated_at: now,
      ...row,
      created_at: row.created_at ?? now,
      history_compacted_up_to: row.history_compacted_up_to ?? 0,
    };
    // named params tolerate missing optional columns via nulls
    const full = data as Record<string, unknown>;
    for (const k of ["title", "mode", "provider_id", "model_id", "agent_name", "meta_json"]) {
      if (full[k] === undefined) full[k] = null;
    }
    this.write(
      this.db.prepare(
        "INSERT INTO sessions(id, workspace, title, mode, provider_id, model_id, agent_name, created_at, updated_at, history_compacted_up_to, meta_json) " +
        "VALUES (@id, @workspace, @title, @mode, @provider_id, @model_id, @agent_name, @created_at, @updated_at, @history_compacted_up_to, @meta_json)",
      ),
      [full],
    );
    return data as unknown as SessionRow;
  }

  getSession(id: string): SessionRow | undefined {
    return this.db.prepare("SELECT * FROM sessions WHERE id = ?").get(id) as SessionRow | undefined;
  }

  listSessions(workspace?: string): SessionRow[] {
    if (workspace !== undefined) {
      return this.db.prepare("SELECT * FROM sessions WHERE workspace = ? ORDER BY updated_at DESC").all(workspace) as SessionRow[];
    }
    return this.db.prepare("SELECT * FROM sessions ORDER BY updated_at DESC").all() as SessionRow[];
  }

  /** /clear: the model starts fresh. Saved messages stay for the transcript, but none load into the next turn. */
  clearHistoryView(sessionId: string): void {
    const last = (this.db.prepare("SELECT COALESCE(MAX(seq), 0) AS last FROM messages WHERE session_id = ?").get(sessionId) as { last: number }).last;
    this.setCompactedUpTo(sessionId, last + 1);
  }

  setCompactedUpTo(sessionId: string, messageIdSeq: number): void {
    this.write(this.db.prepare("UPDATE sessions SET history_compacted_up_to = ?, updated_at = ? WHERE id = ?"),
      [messageIdSeq, Date.now(), sessionId]);
  }

  /** @param metaJson the message's metadata, e.g. which app and model really answered it. */
  appendMessage(sessionId: string, id: string, role: "user" | "assistant" | "system", blocksJson: string, metaJson?: string): number {
    const seq = ((this.db.prepare(
      "SELECT COALESCE(MAX(seq), 0) + 1 AS next FROM messages WHERE session_id = ?",
    ).get(sessionId) as { next: number }).next) as number;
    this.write(
      this.db.prepare("INSERT INTO messages(id, session_id, role, created_at, seq, blocks_json, meta_json) VALUES (?, ?, ?, ?, ?, ?, ?)"),
      [id, sessionId, role, Date.now(), seq, blocksJson, metaJson ?? null],
    );
    this.write(this.db.prepare("UPDATE sessions SET updated_at = ? WHERE id = ?"), [Date.now(), sessionId]);
    return seq;
  }

  listMessages(sessionId: string): Array<{ id: string; role: string; seq: number; blocks_json: string }> {
    return this.db.prepare("SELECT id, role, seq, blocks_json FROM messages WHERE session_id = ? ORDER BY seq ASC")
      .all(sessionId) as Array<{ id: string; role: string; seq: number; blocks_json: string }>;
  }

  /** Messages with seq > pointer (compaction is a logical view, spec 11). */
  listMessagesAfter(sessionId: string, seq: number): Array<{ id: string; role: string; seq: number; blocks_json: string }> {
    return this.db.prepare("SELECT id, role, seq, blocks_json FROM messages WHERE session_id = ? AND seq > ? ORDER BY seq ASC")
      .all(sessionId, seq) as Array<{ id: string; role: string; seq: number; blocks_json: string }>;
  }

  upsertToolCall(
    sessionId: string,
    id: string,
    fields: { parent_tool_call_id?: string; message_id?: string; tool: string; input?: unknown; state: ToolCallState; error?: string; output?: unknown; started_at?: number; finished_at?: number },
  ): void {
    this.write(
      this.db.prepare(`INSERT INTO tool_calls(id, session_id, parent_tool_call_id, message_id, tool, name_args_json, state, started_at, finished_at, error, output_json)
        VALUES (@id, @session_id, @parent_tool_call_id, @message_id, @tool, @name_args_json, @state, @started_at, @finished_at, @error, @output_json)
        ON CONFLICT(id) DO UPDATE SET state=excluded.state, error=excluded.error, finished_at=excluded.finished_at, output_json=excluded.output_json, name_args_json=excluded.name_args_json`),
      [{
        id, session_id: sessionId,
        parent_tool_call_id: fields.parent_tool_call_id ?? null,
        message_id: fields.message_id ?? null,
        tool: fields.tool,
        name_args_json: JSON.stringify(fields.input ?? null),
        state: fields.state,
        started_at: fields.started_at ?? (fields.state === "running" ? Date.now() : null),
        finished_at: fields.finished_at ?? (["done", "failed", "cancelled"].includes(fields.state) ? Date.now() : null),
        error: fields.error ?? null,
        output_json: fields.output !== undefined ? JSON.stringify(fields.output) : null,
      }],
    );
  }

  /** Crash reconciliation: running → failed(server restarted) (spec 11). */
  reconcileRunning(sessionId: string, reason = "server restarted"): number {
    const res = this.db.prepare(
      "UPDATE tool_calls SET state='failed', error=? WHERE session_id = ? AND state IN ('created','ready','running')",
    ).run(reason, sessionId);
    return res.changes;
  }

  listToolCalls(sessionId: string): Array<Record<string, unknown>> {
    return this.db.prepare("SELECT * FROM tool_calls WHERE session_id = ? ORDER BY started_at ASC").all(sessionId) as Array<Record<string, unknown>>;
  }

  setTodos(sessionId: string, todos: TodoItem[]): void {
    const replace = this.db.transaction(() => {
      this.db.prepare("DELETE FROM todos WHERE session_id = ?").run(sessionId);
      const ins = this.db.prepare("INSERT INTO todos(session_id, id, content, status, priority, seq) VALUES (?, ?, ?, ?, ?, ?)");
      for (const t of todos) ins.run(sessionId, t.id, t.content, t.status, t.priority, t.seq);
    });
    replace();
  }

  listTodos(sessionId: string): TodoItem[] {
    return this.db.prepare("SELECT id, content, status, priority, seq FROM todos WHERE session_id = ? ORDER BY seq ASC")
      .all(sessionId) as TodoItem[];
  }

  recordUsage(sessionId: string, fields: { message_id?: string; provider_id?: string; model_id?: string; input_tokens: number; output_tokens: number; cost_usd?: number }): void {
    this.write(
      this.db.prepare("INSERT INTO usage(session_id, message_id, provider_id, model_id, input_tokens, output_tokens, cost_usd, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)"),
      [sessionId, fields.message_id ?? null, fields.provider_id ?? null, fields.model_id ?? null, fields.input_tokens, fields.output_tokens, fields.cost_usd ?? null, Date.now()],
    );
  }

  sumUsage(sessionId: string): { input_tokens: number; output_tokens: number } {
    return this.db.prepare("SELECT COALESCE(SUM(input_tokens),0) AS input_tokens, COALESCE(SUM(output_tokens),0) AS output_tokens FROM usage WHERE session_id = ?")
      .get(sessionId) as { input_tokens: number; output_tokens: number };
  }

  logPermission(sessionId: string, fields: { request_id: string; tool_call_id?: string; tool?: string; decision: string; rule?: string; feedback?: string }): void {
    this.write(
      this.db.prepare("INSERT INTO permissions_log(session_id, request_id, tool_call_id, tool, decision, rule, feedback, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)"),
      [sessionId, fields.request_id, fields.tool_call_id ?? null, fields.tool ?? null, fields.decision, fields.rule ?? null, fields.feedback ?? null, Date.now()],
    );
  }

  /** Audit trail view (spec 11 permissions_log). */
  listPermissions(sessionId: string): Array<Record<string, unknown>> {
    return this.db.prepare("SELECT * FROM permissions_log WHERE session_id = ? ORDER BY created_at ASC").all(sessionId) as Array<Record<string, unknown>>;
  }

  saveCheckpoint(sessionId: string, ckptId: string, turnId: string, manifestJson: string, createdAt: number): void {
    this.write(
      this.db.prepare("INSERT INTO checkpoints(session_id, ckpt_id, turn_id, manifest_json, created_at) VALUES (?, ?, ?, ?, ?) ON CONFLICT(session_id, ckpt_id) DO NOTHING"),
      [sessionId, ckptId, turnId, manifestJson, createdAt],
    );
  }

  listCheckpoints(sessionId: string): Array<{ ckpt_id: string; turn_id: string | null; manifest_json: string; created_at: number }> {
    return this.db.prepare("SELECT ckpt_id, turn_id, manifest_json, created_at FROM checkpoints WHERE session_id = ? ORDER BY created_at ASC")
      .all(sessionId) as Array<{ ckpt_id: string; turn_id: string | null; manifest_json: string; created_at: number }>;
  }

  // ==== Phase 6 additive APIs (server transport support) ====

  /** Updates mutable session metadata (title/mode/provider/model/agent). */
  updateSession(
    sessionId: string,
    patch: Partial<Pick<SessionRow, "title" | "mode" | "provider_id" | "model_id" | "agent_name" | "meta_json">>,
  ): void {
    const allowed = ["title", "mode", "provider_id", "model_id", "agent_name", "meta_json"] as const;
    const sets: string[] = [];
    const args: unknown[] = [];
    for (const key of allowed) {
      if (patch[key] !== undefined) {
        sets.push(`${key} = ?`);
        args.push(patch[key]);
      }
    }
    if (sets.length === 0) return;
    sets.push("updated_at = ?");
    args.push(Date.now(), sessionId);
    this.write(this.db.prepare(`UPDATE sessions SET ${sets.join(", ")} WHERE id = ?`), args);
  }

  /** Deletes a session and every child row (FK cascade is not relied on). */
  deleteSession(sessionId: string): boolean {
    const tx = this.db.transaction(() => {
      for (const table of ["messages", "tool_calls", "todos", "checkpoints", "usage", "permissions_log", "sse_events"]) {
        this.db.prepare(`DELETE FROM ${table} WHERE session_id = ?`).run(sessionId);
      }
      return this.db.prepare("DELETE FROM sessions WHERE id = ?").run(sessionId).changes;
    });
    return tx() > 0;
  }

  /** Removes messages created after a timestamp (used by checkpoint revert). */
  deleteMessagesAfterTime(sessionId: string, createdAtMs: number): number {
    const res = this.db.prepare("DELETE FROM messages WHERE session_id = ? AND created_at > ?").run(sessionId, createdAtMs);
    return res.changes;
  }

  /** Appends an SSE event (monotonic per session; id assigned by caller). */
  appendEvent(sessionId: string, id: number, eventType: string, payloadJson: string): void {
    this.write(
      this.db.prepare("INSERT OR REPLACE INTO sse_events(session_id, id, event_type, payload_json, created_at) VALUES (?, ?, ?, ?, ?)"),
      [sessionId, id, eventType, payloadJson, Date.now()],
    );
    this.write(this.db.prepare("UPDATE sessions SET updated_at = ? WHERE id = ?"), [Date.now(), sessionId]);
  }

  /** Replays events with id > afterId (Last-Event-ID semantics). */
  listEventsAfter(sessionId: string, afterId: number, limit = 10_000): Array<{ id: number; event_type: string; payload_json: string; created_at: number }> {
    return this.db.prepare(
      "SELECT id, event_type, payload_json, created_at FROM sse_events WHERE session_id = ? AND id > ? ORDER BY id ASC LIMIT ?",
    ).all(sessionId, afterId, limit) as Array<{ id: number; event_type: string; payload_json: string; created_at: number }>;
  }

  /** Highest persisted event id (SSE sequence bootstrap after restart). */
  latestEventId(sessionId: string): number {
    const row = this.db.prepare("SELECT MAX(id) AS id FROM sse_events WHERE session_id = ?").get(sessionId) as { id: number | null } | undefined;
    return row?.id ?? 0;
  }

  /** Oldest persisted event id (resync-gap detection). */
  oldestEventId(sessionId: string): number | null {
    const row = this.db.prepare("SELECT MIN(id) AS id FROM sse_events WHERE session_id = ?").get(sessionId) as { id: number | null } | undefined;
    return row?.id ?? null;
  }

  close(): void {
    this.db.close();
  }
}

/* helpers */
function spin(ms: number): void {
  const until = Date.now() + ms;
  while (Date.now() < until) { /* bounded busy-wait keeps the single-writer store deterministic */ }
}
