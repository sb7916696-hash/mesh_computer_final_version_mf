/**
 * HarnessRuntimeEvent — fine-grained events emitted during a turn (spec 1 /
 * master §7.1). The server layer re-emits these over SSE; the CLI prints
 * them; tests assert against them. Never includes raw secrets.
 */

import type { PermissionRequest, Decision } from "../permissions/engine.js";
import type { TodoItem } from "../sessions/sqlite-store.js";

export type TurnStopReason = "stop" | "max_turns" | "loop_guard" | "cancelled" | "error";

export interface TurnUsage {
  inputTokens: number;
  outputTokens: number;
}

/** The real app (provider or CLI agent), model and transport behind one model call. */
export interface AnsweredBy {
  appId: string;
  modelId: string | null;
  transport: string;
  /** "requested" when the agent doesn't report which model answered, only the one asked for. */
  modelSource?: "reported" | "requested";
}

export type HarnessRuntimeEvent =
  | { type: "turn.started"; turnIndex: number }
  | { type: "thinking.delta"; text: string }
  | { type: "message.delta"; text: string }
  | { type: "tool_call.started"; toolUseId: string; toolName: string }
  | { type: "tool_call.delta"; toolUseId: string; toolName: string; argsDelta: string }
  | { type: "tool_call.ready"; toolUseId: string; toolName: string; args: unknown }
  | {
      type: "tool_result.recorded";
      toolUseId: string;
      toolName: string;
      isError: boolean;
      /** truncated char count of the tool_result text */
      chars: number;
    }
  | { type: "usage.updated"; turn: TurnUsage; cumulative: TurnUsage }
  /** One model call's tokens, keyed by its call id, with who really answered and where the figures came from. */
  | { type: "usage.call"; callId: string; inputTokens: number; outputTokens: number; answeredBy: AnsweredBy; source: "provider" | "agent-report"; includesAgentOverhead: boolean }
  /** Who answered the current model call (the router names the real app and model). */
  | { type: "model.answered"; answeredBy: AnsweredBy }
  | {
      type: "context.budget";
      estimatedTokens: number;
      contextWindow: number;
      threshold: number;
      compacted: boolean;
    }
  | { type: "permission.requested"; request: PermissionRequest }
  | { type: "permission.resolved"; requestId: string; decision: Decision; toolUseId?: string; source: "user" | "rule" | "headless" }
  | { type: "todos.updated"; sessionId: string; items: TodoItem[] }
  | { type: "checkpoint.created"; sessionId: string; ckptId: string; turnId: number; file: string | null; note?: string }
  | { type: "compaction.started"; trigger: "auto" | "manual"; estimatedTokens: number; contextWindow: number }
  | { type: "compaction.completed"; beforeTokens: number; afterTokens: number; summaryMessageId: string; droppedMessages: number; retainedMessages: number }
  /** nested child agent event, tagged for the UI Task card (spec 5) */
  | { type: "subagent.event"; parentToolCallId: string; childEvent: HarnessRuntimeEvent }
  | { type: "subagent.completed"; parentToolCallId: string; agentId: string; turnsUsed: number; aborted: boolean }
  /** AskUser / ExitPlanMode style suspension (spec 12): resolved via REST or REPL */
  | {
      type: "question.requested";
      questionId: string;
      toolCallId: string;
      question: { question: string; options: string[]; multiple: boolean; freeText?: string | null };
    }
  | { type: "question.resolved"; questionId: string }
  /** ExitPlanMode suspension (spec 12) */
  | { type: "plan.approval_requested"; requestId: string; toolCallId: string; planMarkdown: string; version: number }
  | { type: "plan.resolved"; requestId: string; kind: "approve" | "reject" | "keep_planning" }
  | { type: "mode.changed"; mode: "default" | "auto" | "acceptEdits" | "plan" | "bypass" }
  /** a transient provider failure (429/5xx/network) is being retried with backoff */
  | { type: "provider.retry"; attempt: number; maxAttempts: number; delayMs: number; reason: string }
  /** the model hit a limit and the router moved the run to another one */
  | { type: "model.switched"; from: { providerId: string; modelId: string }; to: { providerId: string; modelId: string }; reason: string; label?: string }
  | { type: "turn.completed"; turnIndex: number; stopReason: TurnStopReason; usage: TurnUsage; error?: string };

/** Turn-level limits (spec 1: TurnConfig). */
export interface TurnConfig {
  maxTurns: number;
  /** triggers compaction/truncation at fraction of the model context window */
  budgetFraction: number;
  parallelReads: number;
  loopGuardLimit: number;
  /** retries for transient provider failures that happen before any output (default 3) */
  providerRetries?: number;
  /** first backoff delay in ms, doubled on each retry (default 1000) */
  providerRetryBaseMs?: number;
}

export const DEFAULT_TURN_CONFIG: TurnConfig = {
  maxTurns: 50,
  budgetFraction: 0.8,
  parallelReads: 6,
  loopGuardLimit: 3,
};

export type EmitFn = (event: HarnessRuntimeEvent) => void;
