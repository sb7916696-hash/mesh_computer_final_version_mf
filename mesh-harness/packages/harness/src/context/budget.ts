/**
 * Context budget helpers (spec 1 step 2 + spec 9 sketch): char-based token
 * estimation, threshold check, and request-side truncation of oversized
 * tool_result contents (full compaction lands in Phase 4).
 */
import type { CanonicalMessage, ToolResultBlock } from "@harness-studio/shared";

/** ~4 chars per token; deliberately provider-agnostic. */
export function estimateTokens(text: string): number {
  return Math.ceil(text.length / 4);
}

export function historyCharCount(messages: CanonicalMessage[]): number {
  let chars = 0;
  for (const m of messages) {
    chars += m.role.length;
    for (const b of m.blocks) {
      if (b.kind === "text" || b.kind === "thinking") chars += b.text.length;
      else if (b.kind === "tool_use") chars += JSON.stringify(b.input ?? "").length + b.toolName.length;
      else if (b.kind === "tool_result") chars += b.content.reduce((s, c) => s + (c.kind === "text" ? c.text.length : 0), 0);
      else chars += 0;
    }
  }
  return chars;
}

export interface BudgetStatus {
  estimatedTokens: number;
  contextWindow: number;
  thresholdTokens: number;
  needsCompaction: boolean;
}

/**
 * `overheadTokens` is what every request carries besides the conversation: the system prompt
 * and the tool definitions. Leaving it out made the meter read low and compaction start late.
 */
export function checkBudget(messages: CanonicalMessage[], contextWindow: number, fraction: number, overheadTokens = 0, tokensPerEstimate = 1): BudgetStatus {
  // `tokensPerEstimate` is how the provider's own count compared with this estimate on the last
  // request (see calibrationFrom), so a model whose tokens run shorter than 4 characters is not
  // under-counted.
  const historyTokens = Math.ceil((historyCharCount(messages) / 4) * tokensPerEstimate);
  const estimatedTokens = historyTokens + Math.max(0, Math.ceil(overheadTokens * tokensPerEstimate));
  const thresholdTokens = Math.floor(contextWindow * fraction);
  // Compaction can only shrink the conversation, never the system prompt and tool list. When those
  // alone fill the window, compacting a few short messages helps nothing and only repeats itself:
  // a user's "hi"s were compacted every turn, each summary folded into the next (2026-11-02…07).
  const historyWorthCompacting = historyTokens >= Math.max(2_000, Math.floor(contextWindow * 0.2));
  return {
    estimatedTokens,
    contextWindow,
    thresholdTokens,
    needsCompaction: contextWindow > 0 && estimatedTokens >= thresholdTokens && historyWorthCompacting,
  };
}

export const REQUEST_RESULT_MAX_CHARS = 30_000;

/** Head/tail-truncate oversized tool_result text for the outgoing request. */
export function truncateToolResultsForRequest(
  messages: CanonicalMessage[],
  maxChars = REQUEST_RESULT_MAX_CHARS,
): CanonicalMessage[] {
  return messages.map((m) => ({
    ...m,
    blocks: m.blocks.map((b): typeof b => {
      if (b.kind !== "tool_result") return b;
      const tr = b as ToolResultBlock;
      let touched = false;
      const content = tr.content.map((c) => {
        if (c.kind !== "text" || c.text.length <= maxChars) return c;
        touched = true;
        const head = c.text.slice(0, Math.max(0, Math.floor(maxChars * 0.7)));
        const tail = c.text.slice(-Math.max(0, Math.floor(maxChars * 0.2)));
        const middle = c.text.slice(head.length, c.text.length - tail.length);
        const lines = middle.split("\n").length;
        return { kind: "text" as const, text: head + "\n\n[... truncated: " + lines + " more lines (" + middle.length + " chars) not shown. To see them, call the tool again with a narrower request (Read with offset/limit, Grep with a pattern) ...]\n" + tail };
      });
      if (!touched) return tr;
      return { ...tr, content };
    }),
  }));
}

/**
 * How the provider's reported input tokens compare with THE-VEL's own estimate of the same
 * request. Clamped, so one odd report can't swing the budget: the ratio is only trusted between
 * half and double the estimate.
 */
export function calibrationFrom(reportedInputTokens: number, estimatedInputTokens: number): number | null {
  if (!(reportedInputTokens > 0) || !(estimatedInputTokens > 500)) return null;
  return Math.min(2, Math.max(0.5, reportedInputTokens / estimatedInputTokens));
}
