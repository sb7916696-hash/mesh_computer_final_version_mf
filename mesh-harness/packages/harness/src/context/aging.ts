/**
 * Ageing of old tool output in the request.
 *
 * Every step re-sends the conversation, and the biggest part of it is old tool output: a file read
 * ten steps ago, a test log from the start. The model has long since acted on it. Results older
 * than the most recent steps are cut to a short excerpt with a note saying how to get the rest.
 *
 * Only the request changes. The stored history keeps every result in full, and every `tool_use`
 * still has its `tool_result` (the block stays; only its text is shortened), so the loop's
 * invariant holds. Errors are kept longer than successes, because the reason a step failed is
 * what the next step needs.
 *
 * Trade-off: when a result crosses the age boundary, the request changes from that message on, so
 * a provider's prompt cache restarts there. That costs less than re-sending the full text each step.
 */
import type { CanonicalMessage, ToolResultBlock } from "@harness-studio/shared";

export interface AgeOptions {
  /** The newest this many assistant steps keep their results whole. */
  keepRecentSteps: number;
  /** Characters kept of an older successful result. */
  successChars: number;
  /** Characters kept of an older failed result. */
  errorChars: number;
}

export const DEFAULT_AGE: AgeOptions = { keepRecentSteps: 4, successChars: 600, errorChars: 1_500 };

/** The message index from which results are recent: after the Nth assistant message from the end. */
function recentFrom(messages: CanonicalMessage[], keep: number): number {
  let seen = 0;
  for (let i = messages.length - 1; i >= 0; i--) {
    if (messages[i]!.role === "assistant" && ++seen >= keep) return i;
  }
  return 0;
}

export function ageToolResults(messages: CanonicalMessage[], opts: AgeOptions = DEFAULT_AGE): CanonicalMessage[] {
  const boundary = recentFrom(messages, opts.keepRecentSteps);
  return messages.map((m, index) => {
    if (index >= boundary) return m;
    let touched = false;
    const blocks = m.blocks.map((b): typeof b => {
      if (b.kind !== "tool_result") return b;
      const tr = b as ToolResultBlock;
      const limit = tr.isError === true ? opts.errorChars : opts.successChars;
      let changed = false;
      const content = tr.content.map((c) => {
        // An excerpt already trimmed stays as it is (no repeated trimming).
        if (c.kind !== "text" || c.text.length <= limit + 200 || c.text.includes("[older result trimmed")) return c;
        changed = true;
        const head = c.text.slice(0, Math.floor(limit * 0.75));
        const tail = c.text.slice(-Math.floor(limit * 0.25));
        const lines = c.text.slice(head.length, c.text.length - tail.length).split("\n").length;
        return { kind: "text" as const, text: head + "\n[older result trimmed: " + lines + " lines in the middle not shown. The full text is kept; run the tool again, or Read the file, if you need it.]\n" + tail };
      });
      if (!changed) return tr;
      touched = true;
      return { ...tr, content };
    });
    return touched ? { ...m, blocks } : m;
  });
}
