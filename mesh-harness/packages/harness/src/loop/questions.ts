/**
 * Suspension engines for the two user-facing pause points (spec 12 Context /
 * master §7.2): AskUser (single/multi-select + free text) and ExitPlanMode
 * (plan markdown approval). Both mirror PermissionEngine's pending-promise
 * machinery: ask() suspends until an external resolve() or the turn's
 * abort signal (resolved with keep/cancel semantics, never hangs).
 */
import type { EmitFn } from "./runtime-events.js";

export interface QuestionPayload {
  question: string;
  options: string[];
  multiple: boolean;
  freeText?: string | null;
}

export interface QuestionAnswers {
  selections: string[];
  freeText?: string;
}

/** Non-interactive runs have nobody to answer, so asking must not wait forever. */
export interface EngineOptions {
  headless?: boolean;
}

export class QuestionEngine {
  private readonly pending = new Map<
    string,
    { toolCallId: string; payload: QuestionPayload; resolve: (a: QuestionAnswers | null) => void }
  >();
  /** identify the next registered question (tests/UI) */
  private seq = 0;

  constructor(private readonly emit: EmitFn, private readonly options: EngineOptions = {}) {}

  pendingCount(): number {
    return this.pending.size;
  }

  listPending(): Array<{ questionId: string; toolCallId: string; payload: QuestionPayload }> {
    return [...this.pending.entries()].map(([k, v]) => ({ questionId: k, toolCallId: v.toolCallId, payload: v.payload }));
  }

  ask(toolCallId: string, payload: QuestionPayload, signal?: AbortSignal): Promise<QuestionAnswers | null> {
    if (this.options.headless === true) return Promise.resolve(null);
    const questionId = "q-" + (++this.seq);
    return new Promise<QuestionAnswers | null>((resolve) => {
      const onAbort = () => {
        if (this.pending.delete(questionId)) resolve(null);
      };
      this.pending.set(questionId, {
        toolCallId,
        payload,
        resolve: (a) => {
          signal?.removeEventListener("abort", onAbort);
          resolve(a);
        },
      });
      signal?.addEventListener("abort", onAbort, { once: true });
      this.emit({
        type: "question.requested",
        questionId,
        toolCallId,
        question: { question: payload.question, options: payload.options, multiple: payload.multiple, freeText: payload.freeText ?? null },
      });
    });
  }

  resolve(questionId: string, answers: QuestionAnswers | null): boolean {
    const p = this.pending.get(questionId);
    if (!p) return false;
    this.pending.delete(questionId);
    this.emit({ type: "question.resolved", questionId });
    p.resolve(answers);
    return true;
  }
}

export type PlanVerdict =
  | { kind: "approve"; proceedMode: "default" | "acceptEdits"; editedPlan?: string }
  | { kind: "reject"; feedback: string }
  | { kind: "keep_planning" };

export class PlanApprovalEngine {
  private readonly pending = new Map<string, { toolCallId: string; resolve: (v: PlanVerdict | null) => void }>();
  private seq = 0;
  /** last submitted plans (last 5, trimmed) — UI traceability (spec 12) */
  readonly history: Array<{ requestId: string; planMarkdown: string; version: number }> = [];
  /** highest submitted version for the plan card */
  version = 0;

  constructor(private readonly emit: EmitFn, private readonly options: EngineOptions = {}) {}

  pendingCount(): number {
    return this.pending.size;
  }

  /**
   * Pending plan approvals (session hydration / reconnect snapshots).
   * Carries the plan body so a refreshed UI can re-render the approval card
   * without waiting for another `plan.requested` frame.
   */
  listPending(): Array<{
    requestId: string;
    toolCallId: string;
    planMarkdown: string;
    version: number;
  }> {
    return [...this.pending.entries()].map(([requestId, v]) => {
      const entry = this.history.find((h) => h.requestId === requestId);
      return {
        requestId,
        toolCallId: v.toolCallId,
        planMarkdown: entry?.planMarkdown ?? "",
        version: entry?.version ?? this.version,
      };
    });
  }

  request(toolCallId: string, planMarkdown: string, signal?: AbortSignal): Promise<PlanVerdict | null> {
    if (this.options.headless === true) return Promise.resolve(null);
    // consecutive resubmissions bump the version (spec 12: bounded history)
    const duplicateInHistory = this.history.some((h) => h.planMarkdown === planMarkdown);
    if (!duplicateInHistory) this.version += 1;
    const requestId = "plan-" + (++this.seq);
    return new Promise<PlanVerdict | null>((resolve) => {
      const onAbort = () => {
        if (this.pending.delete(requestId)) resolve(null);
      };
      this.pending.set(requestId, { toolCallId, resolve: (v) => {
        signal?.removeEventListener("abort", onAbort);
        resolve(v);
      } });
      signal?.addEventListener("abort", onAbort, { once: true });
      this.history.push({ requestId, planMarkdown, version: this.version });
      while (this.history.length > 5) this.history.shift();
      this.emit({ type: "plan.approval_requested", requestId, toolCallId, planMarkdown, version: this.version });
    });
  }

  resolve(requestId: string, verdict: PlanVerdict | null): boolean {
    const p = this.pending.get(requestId);
    if (!p) return false;
    this.pending.delete(requestId);
    this.emit({ type: "plan.resolved", requestId, kind: verdict?.kind ?? "keep_planning" });
    p.resolve(verdict);
    return true;
  }
}
