/**
 * Context compaction (spec 9 / master §7.1 step 2): when the estimated token
 * budget reaches the threshold, the history collapses to [summary message]
 * plus a recent tail that fits. Compaction is a logical view for callers that
 * persist full history; the summarizer is an LLM call when a provider is
 * available and an ORIGINAL extractive fallback otherwise. Compaction never
 * has allowed-tail-clean-boundary violations (no dangling tool_use/tool_result
 * pair split).
 */
import type { CanonicalMessage } from "@harness-studio/shared";
import { estimateTokens, historyCharCount } from "./budget.js";

const COMPACTED_UP_TO_FLOOR = 0.60;

export interface CallMetadata {
  toolName: string;
  summary: string;
  isError: boolean;
}

/** The summarizer's exact target sections — also used by the extractive fallback. */
export function buildCompactionPrompt(focus?: string, additionalContext: string[] = []): string {
  const lines: string[] = [
    "You are the context-compaction summarizer for an agent session.",
    "Summarize the conversation so this work can continue seamlessly in a fresh context.",
    "Use EXACTLY these sections in order:",
    "## Goal",
    "## Key technical decisions",
    "## Current task list",
    "## Open files and tool state",
    "## Next steps",
    "",
    "Rules:",
    "- Preserve concrete file paths, commands, identifiers, and error text verbatim.",
    "- Do not invent, extrapolate, or leave placeholders in section headers.",
    "- Keep the task list with per-item status markers (pending / in_progress / completed).",
    "- Keep the summary under 800 words.",
  ];
  if (focus !== undefined && focus !== "") lines.push("", "Focus directive from the user: " + focus);
  for (const ctx of additionalContext) lines.push("", "PreCompact hook context: " + ctx);
  return lines.join("\n");
}

/** The goal line of an earlier summary, or null when it has none worth keeping. */
function goalOf(summaryText: string): string | null {
  const m = /## Goal\n([^\n]+)/.exec(summaryText);
  const goal = m?.[1]?.trim() ?? "";
  if (goal === "" || /^\((?:none|no goal text in compacted region)\)$/.test(goal) || goal.startsWith("[Context compaction summary")) return null;
  return goal.slice(0, 600);
}

function messageText(m: CanonicalMessage): string {
  return m.blocks.flatMap((b) => (b.kind === "text" ? [b.text] : [])).join("\n");
}

/**
 * ORIGINAL extractive fallback (used when no summarizer model is configured):
 * walks the messages being compacted and fills the standard sections from
 * actual content only.
 */
export function extractiveSummary(messages: CanonicalMessage[]): string {
  if (messages.length === 0) return "## Goal\n(none)\n\n## Next steps\n(continue the session as normal)";
  const userTexts = messages.filter((m) => m.role === "user").map(messageText).filter((t) => t.length > 0);
  const assistantTexts = messages.filter((m) => m.role === "assistant").map(messageText).filter((t) => t.length > 0);
  const toolCalls: string[] = [];
  for (const m of messages) {
    for (const b of m.blocks) {
      if (b.kind === "tool_use") {
        const target = b.input && typeof b.input === "object"
          ? ((b.input as Record<string, unknown>).file_path ?? (b.input as Record<string, unknown>).path ?? (b.input as Record<string, unknown>).command ?? (b.input as Record<string, unknown>).pattern ?? "")
          : "";
        toolCalls.push(b.toolName + "(" + String(target).slice(0, 160) + ")");
      }
    }
  }
  const goal = userTexts[0] ?? "(no goal text in compacted region)";
  const toolLines = toolCalls.length > 0
    ? toolCalls.slice(-30).map((c) => "- " + c).join("\n")
    : "(no tool calls)";
  const lastAssistant = [...assistantTexts].reverse().find((t) => t.length > 0) ?? "";
  return [
    "## Goal",
    goal.length > 600 ? goal.slice(0, 600) + " [...]" : goal,
    "",
    "## Key technical decisions",
    assistantTexts.length > 0 ? "Recent assistant notes:\n- " + assistantTexts.slice(-6).map((t) => (t.length > 400 ? t.slice(0, 400) + " [...]" : t)).join("\n- ") : "(none recorded)",
    "",
    "## Current task list",
    "(task state preserved from TodoWrite tool; see todos panel)",
    "",
    "## Open files and tool state",
    toolLines,
    "",
    "## Next steps",
    lastAssistant.length > 0 ? (lastAssistant.length > 600 ? lastAssistant.slice(0, 600) + " [...]" : lastAssistant) : "(continue from the last tool results)",
  ].join("\n");
}

function isUserToolResultHolder(m: CanonicalMessage): boolean {
  return m.role === "user" && m.blocks.some((b) => b.kind === "tool_result");
}

/**
 * Picks the retained tail: newest messages up to `maxTokens`, always starting
 * from the end; the final cut point is nudged forward until the retained
 * window does not begin on a user tool_result holder whose tool_use was
 * dropped (history-integrity invariant).
 */
export function chooseRetainedTail(messages: CanonicalMessage[], maxTokens: number): CanonicalMessage[] {
  if (messages.length === 0) return [];
  let acc = 0;
  let start = messages.length - 1;
  let kept = 0;
  for (let i = messages.length - 1; i >= 0; i--) {
    const msg = messages[i];
    if (msg === undefined) break;
    const t = Math.ceil(historyCharCount([msg]) / 4);
    if (i !== messages.length - 1 && acc + t > maxTokens) break;
    acc += t;
    start = i;
    kept++;
  }
  if (kept === 0) {
    start = messages.length - 1;
  }
  // clean-boundary nudge: never begin on a tool_result-holder (its tool_use
  // lives in a dropped assistant message)
  const tailMsg = messages[start];
  if (tailMsg !== undefined && isUserToolResultHolder(tailMsg)) {
    // advance past tool_result-holders at the window start (keep at least one)
    while (start < messages.length - 1 && isUserToolResultHolder(messages[start]!)) start++;
  }
  return messages.slice(start);
}

export interface CompactionOutcome {
  summaryMessage: CanonicalMessage;
  retained: CanonicalMessage[];
  droppedMessages: CanonicalMessage[];
  beforeTokens: number;
  afterTokens: number;
}

export interface CompactionRequest {
  messages: CanonicalMessage[];
  window: number;
  /** Compaction model call; absent → extractive fallback. */
  summarizer?: (prompt: string, region: CanonicalMessage[]) => Promise<string>;
  focus?: string;
  additionalContext?: string[];
  /** retained-tail budget as a fraction of the window (default 0.60) */
  floorFraction?: number;
}

/** True for the message compaction puts in place of what it summarized. */
export function isCompactionSummary(message: CanonicalMessage): boolean {
  return message.id.startsWith("compaction-");
}

/**
 * Saved history after the compaction marker, in the order the model saw it. The summary row is
 * written after the messages compaction kept, so it is moved to the front; older summaries go.
 */
export function orderCompactedHistory(messages: CanonicalMessage[]): CanonicalMessage[] {
  let last = -1;
  messages.forEach((message, i) => {
    if (isCompactionSummary(message)) last = i;
  });
  if (last === -1) return messages;
  const summary = messages[last]!;
  return [summary, ...messages.filter((message, i) => i !== last && !isCompactionSummary(message))];
}

export async function compactHistory(req: CompactionRequest): Promise<CompactionOutcome> {
  const beforeTokens = Math.ceil(historyCharCount(req.messages) / 4);
  const maxTokens = Math.max(1_000, Math.floor(req.window * (req.floorFraction ?? COMPACTED_UP_TO_FLOOR)));
  const tail = chooseRetainedTail(req.messages, maxTokens);
  // Signed thinking is bound to the exact history it was produced under, so a
  // retained turn may keep its text and tool calls but not its thinking.
  const retained = tail.map((m) =>
    m.blocks.some((b) => b.kind === "thinking")
      ? { ...m, blocks: m.blocks.filter((b) => b.kind !== "thinking") }
      : m,
  );
  const droppedEnd = req.messages.length - retained.length;
  const dropped = req.messages.slice(0, droppedEnd);
  // An earlier summary is not summarized again (that nested each summary inside the next): only
  // its goal is carried over, once, when the new region doesn't state one.
  const region = dropped.filter((m) => !isCompactionSummary(m));
  const earlierGoal = dropped.filter(isCompactionSummary).map((m) => goalOf(messageText(m))).find((g) => g !== null) ?? null;
  const prompt = buildCompactionPrompt(req.focus, req.additionalContext ?? []);
  let body: string;
  if (req.summarizer !== undefined) {
    try {
      body = await req.summarizer(prompt, region);
    } catch (e) {
      body = "[summarizer failed: " + (e as Error).message + "]\n\n" + extractiveSummary(region);
    }
  } else {
    body = extractiveSummary(region);
  }
  if (earlierGoal !== null && /## Goal\n\(no goal text in compacted region\)|## Goal\n\(none\)/.test(body)) {
    body = body.replace(/## Goal\n\((?:no goal text in compacted region|none)\)/, "## Goal\n" + earlierGoal);
  } else if (earlierGoal !== null && !body.includes(earlierGoal)) {
    body = "Earlier goal: " + earlierGoal + "\n\n" + body;
  }
  const summaryMessage: CanonicalMessage = {
    id: "compaction-" + Date.now() + "-" + Math.random().toString(36).slice(2, 8),
    role: "user",
    blocks: [{ kind: "text", text: "[Context compaction summary — history collapsed per spec 9]\n\n" + body }],
  };
  const afterMessages = [summaryMessage, ...retained];
  return {
    summaryMessage,
    retained,
    droppedMessages: dropped,
    beforeTokens,
    afterTokens: Math.ceil(historyCharCount(afterMessages) / 4),
  };
}

export { estimateTokens };
