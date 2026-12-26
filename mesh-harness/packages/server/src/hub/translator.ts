/**
 * Engine event → Section 11 SSE catalog translator (master §10.2).
 *
 * The engine emits fine-grained canonical events (spec 1); the wire contract
 * is a different, UI-oriented vocabulary. This adapter is stateful on purpose:
 * - `message.started` is synthesized before the first `message.delta`,
 * - `tool_call.started` is emitted twice by the engine per tool id and must be
 *   deduplicated,
 * - `message.completed` is synthesized when the turn ends,
 * - suspension resolutions (`question.resolved`, `plan.resolved`,
 *   `mode.changed`, `context.budget`) fold into `session.updated`,
 * - nested subagent events become one `subagent.event` envelope each.
 *
 * `tool.output_delta` is reserved by the contract but the phase-3 Bash tool
 * buffers its output; nothing can be emitted for it yet (documented in
 * docs/progress.md).
 */
import type { HarnessRuntimeEvent } from "@harness-studio/harness";

export interface SseEvent {
  event: string;
  data: Record<string, unknown>;
}

const STATUS_BY_STOP_REASON: Record<string, string> = {
  stop: "completed",
  max_turns: "max_turns",
  loop_guard: "loop_guard",
};

export class SseTranslator {
  private readonly startedTools = new Set<string>();
  private readonly runningTools = new Set<string>();
  private readonly children = new Map<string, SseTranslator>();
  private openMessageId: string | null = null;
  private messageSeq = 0;

  constructor(private readonly sessionId = "") {}

  /** Translates one engine event into zero or more wire events. */
  translate(event: HarnessRuntimeEvent): SseEvent[] {
    switch (event.type) {
      case "turn.started": {
        const out = this.closeMessage();
        this.startedTools.clear();
        this.runningTools.clear();
        out.push({ event: "turn.started", data: { turnIndex: event.turnIndex } });
        return out;
      }

      case "thinking.delta": {
        const data: Record<string, unknown> = { text: event.text };
        if (this.openMessageId !== null) data.messageId = this.openMessageId;
        return [{ event: "thinking.delta", data }];
      }

      case "message.delta": {
        const out: SseEvent[] = [];
        if (this.openMessageId === null) {
          this.openMessageId = "msg-" + (++this.messageSeq);
          out.push({ event: "message.started", data: { messageId: this.openMessageId } });
        }
        out.push({ event: "message.delta", data: { messageId: this.openMessageId, text: event.text } });
        return out;
      }

      case "tool_call.started": {
        const data = { toolCallId: event.toolUseId, toolName: event.toolName };
        if (this.startedTools.has(event.toolUseId)) return [];
        this.startedTools.add(event.toolUseId);
        return [{ event: "tool.started", data }];
      }

      case "tool_call.delta":
        return [{
          event: "tool.input_delta",
          data: { toolCallId: event.toolUseId, toolName: event.toolName, delta: event.argsDelta },
        }];

      case "tool_call.ready": {
        if (this.runningTools.has(event.toolUseId)) return [];
        this.runningTools.add(event.toolUseId);
        return [{
          event: "tool.running",
          data: { toolCallId: event.toolUseId, toolName: event.toolName, input: event.args },
        }];
      }

      case "tool_result.recorded":
        return [{
          event: "tool.completed",
          data: {
            toolCallId: event.toolUseId,
            toolName: event.toolName,
            isError: event.isError,
            chars: event.chars,
          },
        }];

      case "usage.updated":
        return [{
          event: "usage.updated",
          data: { turn: event.turn, cumulative: event.cumulative },
        }];

      case "context.budget":
        return [{
          event: "session.updated",
          data: {
            kind: "context.budget",
            estimatedTokens: event.estimatedTokens,
            contextWindow: event.contextWindow,
            threshold: event.threshold,
            compacted: event.compacted,
          },
        }];

      case "permission.requested":
        return [{
          event: "permission.requested",
          data: { ...event.request },
        }];

      case "permission.resolved":
        return [{
          event: "permission.resolved",
          data: {
            requestId: event.requestId,
            decision: event.decision,
            ...(event.toolUseId !== undefined ? { toolUseId: event.toolUseId } : {}),
            source: event.source,
          },
        }];

      case "todos.updated":
        return [{ event: "todos.updated", data: { items: event.items } }];

      case "checkpoint.created":
        return [{
          event: "checkpoint.created",
          data: {
            ckptId: event.ckptId,
            turnId: event.turnId,
            file: event.file,
            ...(event.note !== undefined ? { note: event.note } : {}),
          },
        }];

      case "compaction.started":
        return [{
          event: "compaction.started",
          data: {
            trigger: event.trigger,
            estimatedTokens: event.estimatedTokens,
            contextWindow: event.contextWindow,
          },
        }];

      case "compaction.completed":
        return [{
          event: "compaction.completed",
          data: {
            beforeTokens: event.beforeTokens,
            afterTokens: event.afterTokens,
            summaryMessageId: event.summaryMessageId,
            droppedMessages: event.droppedMessages,
            retainedMessages: event.retainedMessages,
          },
        }];

      case "subagent.event": {
        const child = this.child(event.parentToolCallId);
        const inner = child.translate(event.childEvent);
        return inner.map((ev) => ({
          event: "subagent.event",
          data: { parentToolCallId: event.parentToolCallId, event: ev.event, data: ev.data },
        }));
      }

      case "subagent.completed":
        return [{
          event: "subagent.event",
          data: {
            parentToolCallId: event.parentToolCallId,
            event: "subagent.completed",
            data: { agentId: event.agentId, turnsUsed: event.turnsUsed, aborted: event.aborted },
          },
        }];

      case "question.requested":
        return [{
          event: "question.requested",
          data: {
            questionId: event.questionId,
            toolCallId: event.toolCallId,
            question: event.question,
          },
        }];

      case "question.resolved":
        return [{
          event: "session.updated",
          data: { kind: "question.resolved", questionId: event.questionId },
        }];

      case "plan.approval_requested":
        return [{
          event: "plan.requested",
          data: {
            requestId: event.requestId,
            toolCallId: event.toolCallId,
            planMarkdown: event.planMarkdown,
            version: event.version,
          },
        }];

      case "plan.resolved":
        return [{
          event: "session.updated",
          data: { kind: "plan.resolved", requestId: event.requestId, verdict: event.kind },
        }];

      case "mode.changed":
        return [{
          event: "session.updated",
          data: { kind: "mode.changed", mode: event.mode },
        }];

      case "provider.retry":
        return [{
          event: "session.updated",
          data: {
            kind: "provider.retry",
            attempt: event.attempt,
            maxAttempts: event.maxAttempts,
            delayMs: event.delayMs,
            reason: event.reason,
          },
        }];

      case "model.switched":
        return [{
          event: "session.updated",
          data: { kind: "model.switched", from: event.from, to: event.to, reason: event.reason, label: event.label ?? null },
        }];

      case "turn.completed": {
        const out = this.closeMessage();
        if (event.stopReason === "cancelled") {
          out.push({
            event: "turn.aborted",
            data: { turnIndex: event.turnIndex, stopReason: event.stopReason, usage: event.usage },
          });
        } else if (event.stopReason === "error") {
          out.push({
            event: "turn.error",
            data: {
              turnIndex: event.turnIndex,
              stopReason: event.stopReason,
              usage: event.usage,
              ...(event.error !== undefined ? { message: event.error } : {}),
            },
          });
        } else {
          out.push({
            event: "turn.completed",
            data: {
              turnIndex: event.turnIndex,
              stopReason: event.stopReason,
              status: STATUS_BY_STOP_REASON[event.stopReason] ?? event.stopReason,
              usage: event.usage,
            },
          });
        }
        this.startedTools.clear();
        this.runningTools.clear();
        return out;
      }

      default:
        return [];
    }
  }

  /** True while an assistant text message is open on the wire. */
  hasOpenMessage(): boolean {
    return this.openMessageId !== null;
  }

  private closeMessage(): SseEvent[] {
    if (this.openMessageId === null) return [];
    const messageId = this.openMessageId;
    this.openMessageId = null;
    return [{ event: "message.completed", data: { messageId } }];
  }

  private child(parentToolCallId: string): SseTranslator {
    let t = this.children.get(parentToolCallId);
    if (t === undefined) {
      t = new SseTranslator(this.sessionId);
      this.children.set(parentToolCallId, t);
    }
    return t;
  }
}
