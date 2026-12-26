/**
 * Loop guard (spec 1 edge cases): N=3 identical failing tool calls in a row
 * trip a hard stop with a diagnostic message for the model, so the agent never
 * spins on a keystuck error.
 */
function stableStringify(value: unknown): string {
  if (value === null || typeof value !== "object") return JSON.stringify(value) ?? "null";
  if (Array.isArray(value)) return "[\"array\"," + value.map(stableStringify).join(",") + "]";
  const obj = value as Record<string, unknown>;
  const keys = Object.keys(obj).sort();
  return "{\"obj\"," + keys.map((k) => JSON.stringify(k) + ":" + stableStringify(obj[k])).join(",") + "}";
}

export interface LoopGuardRecord {
  tripped: boolean;
  streak: number;
}

export class LoopGuard {
  private lastKey: string | null = null;
  private streak = 0;

  constructor(readonly limit = 3) {}

  /** Call once per executed tool call, with its outcome. */
  record(toolName: string, input: unknown, isError: boolean): LoopGuardRecord {
    if (!isError) {
      this.lastKey = null;
      this.streak = 0;
      return { tripped: false, streak: 0 };
    }
    const key = toolName + "|" + stableStringify(input);
    if (key === this.lastKey) {
      this.streak += 1;
    } else {
      this.lastKey = key;
      this.streak = 1;
    }
    return { tripped: this.streak >= this.limit, streak: this.streak };
  }
}
