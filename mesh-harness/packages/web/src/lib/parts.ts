/**
 * Part-based transcript projection (spec 16 §Data Shapes).
 *
 * One factory serves both live SSE frames and `GET /api/sessions/:id`
 * hydration, so a replayed session renders exactly like the one that streamed.
 * Tool results are stored as `user` messages containing only `tool_result`
 * blocks; they are folded into the owning tool part instead of rendered.
 */
import type { Block, SessionDetailResponse } from "@harness-studio/shared";
import { diffFromToolInput, type DiffResult } from "./diff";

export interface FileAttachment {
  type: "file" | "image";
  path: string;
  lineRange?: [number, number];
}

export type ToolState =
  | "streaming"
  | "waiting"
  | "running"
  | "done"
  | "failed"
  | "cancelled"
  | "denied";

export interface UserPart {
  kind: "user";
  id: string;
  messageId: string | null;
  text: string;
  attachments: FileAttachment[];
}

export interface ThinkingPart {
  kind: "thinking";
  id: string;
  text: string;
  live: boolean;
  startedAt: number;
  endedAt?: number;
}

export interface TextPart {
  kind: "text";
  id: string;
  messageId: string | null;
  text: string;
  live: boolean;
}

export interface ToolPart {
  kind: "tool";
  id: string;
  toolCallId: string;
  name: string;
  input: unknown;
  rawArgs: string;
  state: ToolState;
  output: string;
  isError: boolean;
  startedAt?: number;
  finishedAt?: number;
  diff: DiffResult | null;
  parentToolCallId?: string;
  childParts: TranscriptPart[];
}

/** Whether a shell command is running right now, a subagent's included. */
export function commandRunning(parts: TranscriptPart[]): boolean {
  return parts.some((part) => part.kind === "tool" && ((part.name === "Bash" && part.state === "running") || commandRunning(part.childParts)));
}

export const LOCAL_NOTICE_PREFIX = "notice-";

export type StreamItem = { kind: "part"; part: TranscriptPart } | { kind: "work"; id: string; parts: TranscriptPart[] };

/** Tool calls, reasoning and progress notes: the work behind a reply, shown folded. Errors stay out in the open. */
function isWork(part: TranscriptPart): boolean {
  return part.kind === "tool" || part.kind === "thinking" || (part.kind === "notice" && part.tone !== "error");
}

/** Runs of work between the user's messages and the agent's replies, each folded into one line. */
/**
 * Ids that stay the same when the session is reloaded: a tool call's id, otherwise the part's.
 * A work line remembers being open by these, so a reload or a new step doesn't close it.
 */
export function workAnchors(parts: TranscriptPart[]): string[] {
  return parts.map((part) => (part.kind === "tool" ? "tool:" + part.toolCallId : part.id));
}

export function groupWork(parts: TranscriptPart[]): StreamItem[] {
  const items: StreamItem[] = [];
  for (const part of parts) {
    const last = items[items.length - 1];
    if (isWork(part)) {
      if (last?.kind === "work") last.parts.push(part);
      else items.push({ kind: "work", id: "work-" + part.id, parts: [part] });
    } else {
      items.push({ kind: "part", part });
    }
  }
  return items;
}

export interface NoticePart {
  kind: "notice";
  id: string;
  text: string;
  tone: "info" | "warn" | "error";
}

export type TranscriptPart = UserPart | ThinkingPart | TextPart | ToolPart | NoticePart;

function anchorOf(part: TranscriptPart): string {
  if (part.kind === "tool") return "tool:" + part.toolCallId;
  if ((part.kind === "user" || part.kind === "text") && part.messageId !== null) return "message:" + part.messageId;
  return part.id;
}

/**
 * Command output and failure notices exist only in this view, so reloading the session
 * from the server would lose them, an error message just as it appears. Each goes back
 * after the part it followed, or at the end if that part was still being streamed.
 */
export function keepLocalNotices(previous: TranscriptPart[], reloaded: TranscriptPart[]): TranscriptPart[] {
  const parts = [...reloaded];
  let anchor: string | null = null;
  for (const part of previous) {
    if (part.kind !== "notice" || !part.id.startsWith(LOCAL_NOTICE_PREFIX)) {
      anchor = anchorOf(part);
      continue;
    }
    const after = anchor === null ? -1 : parts.map(anchorOf).lastIndexOf(anchor);
    if (anchor !== null && after < 0) parts.push(part);
    else parts.splice(after + 1, 0, part);
    anchor = part.id;
  }
  return parts;
}

/** True while a part should keep the "live" caret/collapse affordances. */
export function partIsLive(part: TranscriptPart): boolean {
  return (part.kind === "text" && part.live) || (part.kind === "thinking" && part.live);
}

const ATTACHMENT_MARKER = "\n\nAttached context:\n";

/** Recovers the pills the composer sent from the composed user text. */
export function splitAttachments(text: string): { body: string; attachments: FileAttachment[] } {
  const index = text.indexOf(ATTACHMENT_MARKER);
  if (index < 0) return { body: text, attachments: [] };
  const body = text.slice(0, index);
  const lines = text.slice(index + ATTACHMENT_MARKER.length).split("\n");
  const attachments: FileAttachment[] = [];
  for (const line of lines) {
    const match = /^- (file|image): (.+?)(?::(\d+)-(\d+))?$/.exec(line.trim());
    if (match === null) continue;
    const range =
      match[3] !== undefined && match[4] !== undefined
        ? ([Number(match[3]), Number(match[4])] as [number, number])
        : undefined;
    attachments.push({
      type: match[1] === "image" ? "image" : "file",
      path: match[2] ?? "",
      ...(range !== undefined ? { lineRange: range } : {}),
    });
  }
  return { body, attachments };
}

interface ParsedOutput {
  text: string;
  isError: boolean;
}

function parseOutput(raw: unknown): ParsedOutput {
  if (raw === null || raw === undefined) return { text: "", isError: false };
  if (typeof raw !== "string") return { text: "", isError: false };
  try {
    const parsed = JSON.parse(raw) as { text?: unknown; isError?: unknown };
    return {
      text: typeof parsed.text === "string" ? parsed.text : "",
      isError: parsed.isError === true,
    };
  } catch {
    return { text: raw, isError: false };
  }
}

function stateFromRow(state: unknown, isError: boolean): ToolState {
  switch (state) {
    case "done":
      return isError ? "failed" : "done";
    case "failed":
      return "failed";
    case "cancelled":
      return "cancelled";
    case "running":
    case "ready":
    case "created":
    case "waiting":
      return "running";
    default:
      return isError ? "failed" : "done";
  }
}

function num(value: unknown): number | undefined {
  return typeof value === "number" && Number.isFinite(value) ? value : undefined;
}

export function toolPartFrom(
  toolCallId: string,
  name: string,
  input: unknown,
  row?: Record<string, unknown>,
): ToolPart {
  const output = parseOutput(row?.output_json);
  const isError = output.isError || row?.state === "failed";
  return {
    kind: "tool",
    id: toolCallId,
    toolCallId,
    name,
    input,
    rawArgs: "",
    state: row === undefined ? "running" : stateFromRow(row.state, output.isError),
    output: output.text,
    isError,
    ...(num(row?.started_at) !== undefined ? { startedAt: num(row?.started_at) } : {}),
    ...(num(row?.finished_at) !== undefined ? { finishedAt: num(row?.finished_at) } : {}),
    diff: diffFromToolInput(name, input),
    ...(typeof row?.parent_tool_call_id === "string"
      ? { parentToolCallId: row.parent_tool_call_id }
      : {}),
    childParts: [],
  };
}

export function projectTranscript(detail: SessionDetailResponse): TranscriptPart[] {
  const rows = new Map<string, Record<string, unknown>>();
  for (const row of detail.toolCalls) {
    const id = row["id"];
    if (typeof id === "string") rows.set(id, row);
  }

  const parts: TranscriptPart[] = [];
  let seq = 0;

  for (const message of detail.messages) {
    const blocks = (message.blocks ?? []) as Block[];
    if (message.role === "system") {
      const text = blocks
        .filter((b): b is Extract<Block, { kind: "text" }> => b.kind === "text")
        .map((b) => b.text)
        .join("");
      if (text.trim() !== "") {
        parts.push({ kind: "notice", id: message.id + "-sys-" + seq++, text, tone: "info" });
      }
      continue;
    }

    if (message.role === "user") {
      const text = blocks
        .filter((b): b is Extract<Block, { kind: "text" }> => b.kind === "text")
        .map((b) => b.text)
        .join("");
      // Pure tool_result carriers are folded into the tool part below.
      if (text.trim() === "") continue;
      // THE-VEL talking to the model, not the user talking.
      if (text.startsWith("<harness_reminder>")) continue;
      const split = splitAttachments(text);
      parts.push({
        kind: "user",
        id: message.id,
        messageId: message.id,
        text: split.body,
        attachments: split.attachments,
      });
      continue;
    }

    for (const block of blocks) {
      if (block.kind === "thinking") {
        if (block.text.trim() === "") continue;
        parts.push({
          kind: "thinking",
          id: message.id + "-th-" + seq++,
          text: block.text,
          live: false,
          startedAt: 0,
        });
      } else if (block.kind === "text") {
        if (block.text.trim() === "") continue;
        parts.push({
          kind: "text",
          id: message.id + "-tx-" + seq++,
          messageId: message.id,
          text: block.text,
          live: false,
        });
      } else if (block.kind === "tool_use") {
        parts.push(toolPartFrom(block.toolUseId, block.toolName, block.input, rows.get(block.toolUseId)));
      }
    }
  }

  // Nest child tool calls (subagent rows carry parent_tool_call_id).
  const tools = new Map<string, ToolPart>();
  for (const part of parts) if (part.kind === "tool") tools.set(part.toolCallId, part);

  const top: TranscriptPart[] = [];
  for (const part of parts) {
    if (part.kind === "tool" && part.parentToolCallId !== undefined) {
      const parent = tools.get(part.parentToolCallId);
      if (parent !== undefined) {
        parent.childParts.push(part);
        continue;
      }
    }
    top.push(part);
  }
  return top;
}

/* ------------------------------ live helpers ------------------------------ */

export function appendText(parts: TranscriptPart[], messageId: string, delta: string): TranscriptPart[] {
  const index = parts.findIndex((p) => p.kind === "text" && p.id === messageId);
  if (index < 0) {
    return [
      ...parts,
      { kind: "text", id: messageId, messageId, text: delta, live: true },
    ];
  }
  const target = parts[index];
  if (target === undefined || target.kind !== "text") return parts;
  const next = [...parts];
  next[index] = { ...target, text: target.text + delta };
  return next;
}

export function closeText(parts: TranscriptPart[], messageId: string): TranscriptPart[] {
  const index = parts.findIndex((p) => p.kind === "text" && p.id === messageId);
  if (index < 0) return parts;
  const target = parts[index];
  if (target === undefined || target.kind !== "text" || !target.live) return parts;
  const next = [...parts];
  next[index] = { ...target, live: false };
  return next;
}

export function updateTool(
  parts: TranscriptPart[],
  toolCallId: string,
  updater: (part: ToolPart) => ToolPart,
): TranscriptPart[] {
  const index = parts.findIndex((p) => p.kind === "tool" && p.toolCallId === toolCallId);
  if (index < 0) return parts;
  const target = parts[index];
  if (target === undefined || target.kind !== "tool") return parts;
  const next = [...parts];
  next[index] = updater(target);
  return next;
}

export function closeThinking(parts: TranscriptPart[], now = Date.now()): TranscriptPart[] {
  let changed = false;
  const next = parts.map((part) => {
    if (part.kind !== "thinking" || !part.live) return part;
    changed = true;
    return { ...part, live: false, endedAt: now };
  });
  return changed ? next : parts;
}

export function appendThinking(
  parts: TranscriptPart[],
  liveId: string,
  delta: string,
  now = Date.now(),
): { parts: TranscriptPart[]; created: boolean } {
  const index = parts.findIndex((p) => p.kind === "thinking" && p.id === liveId);
  if (index < 0) {
    return {
      parts: [
        ...parts,
        { kind: "thinking", id: liveId, text: delta, live: true, startedAt: now },
      ],
      created: true,
    };
  }
  const target = parts[index];
  if (target === undefined || target.kind !== "thinking") return { parts, created: false };
  const next = [...parts];
  next[index] = { ...target, text: target.text + delta, live: true };
  return { parts: next, created: false };
}

/**
 * Applies one nested `subagent.event` frame to a child part list. Mirrors the
 * top-level handlers but works on an isolated array.
 */
export function applyChildEvent(
  childParts: TranscriptPart[],
  event: string,
  data: Record<string, unknown>,
): TranscriptPart[] {
  const str = (value: unknown): string => (typeof value === "string" ? value : "");
  switch (event) {
    case "message.started":
    case "message.delta": {
      const id = str(data.messageId) || "child-message";
      return appendText(childParts, id, event === "message.delta" ? str(data.text) : "");
    }
    case "message.completed":
      return closeText(childParts, str(data.messageId));
    case "thinking.delta": {
      const id = str(data.messageId) || "child-thinking";
      return appendThinking(childParts, id, str(data.text)).parts;
    }
    case "tool.started": {
      const toolCallId = str(data.toolCallId);
      if (childParts.some((p) => p.kind === "tool" && p.toolCallId === toolCallId)) return childParts;
      return [
        ...childParts,
        toolPartFrom(toolCallId, str(data.toolName), null, undefined),
      ];
    }
    case "tool.running":
      return updateTool(childParts, str(data.toolCallId), (part) => ({
        ...part,
        input: data.input,
        state: "running",
        startedAt: part.startedAt ?? Date.now(),
        diff: diffFromToolInput(part.name, data.input) ?? part.diff,
      }));
    case "tool.completed":
      return updateTool(childParts, str(data.toolCallId), (part) => ({
        ...part,
        state: data.isError === true ? "failed" : "done",
        isError: data.isError === true,
        finishedAt: Date.now(),
      }));
    case "turn.started":
      return closeThinking(childParts);
    default:
      return childParts;
  }
}
