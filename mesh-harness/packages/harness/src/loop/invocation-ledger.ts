/**
 * The invocation ledger: one row per model invocation, successful or not, with its timing and its
 * tokens as the provider or agent reported them. A step that the router hands from one model to
 * the next (the first gave up before any output) is several invocations, one per model.
 *
 * Unknown is kept unknown: a call whose tokens weren't reported is stored with NULL counts and
 * `usageSource: "unknown"`, never as zero. THE-VEL's own estimate of what it sent is kept apart.
 */
import { randomUUID } from "node:crypto";
import type { InvocationRow, SessionStore } from "../sessions/sqlite-store.js";
import type { AnsweredBy } from "./runtime-events.js";

export interface LedgerBase {
  store?: SessionStore;
  sessionId?: string;
  turnIndex: number;
  providerId: string;
  modelId: string;
  /** THE-VEL's estimate of the request it sent (history, system prompt and tools). */
  estimatedInputTokens: number;
}

type Open = Omit<InvocationRow, "durationMs" | "success" | "sessionId">;

export class InvocationLedger {
  private current: Open;
  private closed = false;

  /** `counter` is shared by every attempt of one step, so attempts are numbered in order. */
  constructor(private readonly base: LedgerBase, private readonly counter: { n: number }, private readonly now: () => number = Date.now) {
    this.current = this.open();
  }

  private open(): Open {
    return {
      id: "inv-" + randomUUID(),
      turnIndex: this.base.turnIndex,
      attempt: this.counter.n++,
      providerId: this.base.providerId,
      appId: this.base.providerId,
      modelId: this.base.modelId,
      transport: "api",
      startedAt: this.now(),
      usageSource: "unknown",
      estimatedInputTokens: this.base.estimatedInputTokens,
    };
  }

  answeredBy(by: AnsweredBy): void {
    this.current.appId = by.appId;
    if (by.modelId !== null) this.current.modelId = by.modelId;
    else delete this.current.modelId;
    this.current.transport = by.transport;
    if (by.modelSource !== undefined) this.current.modelSource = by.modelSource;
  }

  /** The first text or tool call (not status lines). */
  output(): void {
    this.current.firstOutputMs ??= this.now() - this.current.startedAt;
  }

  usage(inputTokens: number, outputTokens: number, source: "provider" | "agent-report"): void {
    this.current.inputTokens = (this.current.inputTokens ?? 0) + inputTokens;
    this.current.outputTokens = (this.current.outputTokens ?? 0) + outputTokens;
    this.current.usageSource = source === "agent-report" ? "agent_report" : "provider";
  }

  /** The router moved on to the next model: this one's record closes as failed, a new one opens. */
  attemptFailed(reason: string, state?: string): void {
    this.write(false, state ?? "failed", reason);
    this.current = this.open();
  }

  /** The end of this attempt. Safe to call more than once. */
  close(success: boolean, errorKind?: string, error?: string): void {
    if (this.closed) return;
    this.closed = true;
    this.write(success, errorKind, error);
  }

  private write(success: boolean, errorKind?: string, error?: string): void {
    const { store, sessionId } = this.base;
    if (store === undefined || sessionId === undefined) return;
    try {
      store.recordInvocation({
        ...this.current,
        sessionId,
        durationMs: Math.max(0, this.now() - this.current.startedAt),
        success,
        ...(errorKind !== undefined ? { errorKind } : {}),
        ...(error !== undefined ? { error } : {}),
      });
    } catch { /* the ledger never breaks a turn */ }
  }
}
