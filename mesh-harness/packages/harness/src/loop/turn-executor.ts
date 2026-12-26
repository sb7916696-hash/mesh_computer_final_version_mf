/**
 * Turn executor (spec 1 steps 4-6): validate + batch + execute assistant
 * tool_use blocks. Per-call pipeline (master §7.1 step 4 order):
 *   permission (deny/ask-suspend) → PreToolUse hooks (mutate input) → zod
 *   validation → checkpoint snapshot (mutating tools) → execute → spill or
 *   truncate oversized output → PostToolUse hooks (annotations).
 * Results come back in tool-call order. Failures never throw — they become
 * isError tool_results the model can self-correct from.
 */
import type { ToolResultBlock, ToolUseBlock } from "@harness-studio/shared";
import type { BuiltinTool, ToolContext, ToolOut } from "../tools/registry.js";
import type { EmitFn } from "./runtime-events.js";
import type { PermissionEngine } from "../permissions/engine.js";
import type { HookRunner } from "../hooks/runner.js";
import type { TurnCheckpointer } from "../sessions/checkpoints.js";
import type { SpillStore } from "../context/spill.js";
import { spilledExcerpt } from "../context/spill.js";
import type { SessionStore } from "../sessions/sqlite-store.js";

export const EXECUTED_RESULT_MAX_CHARS = 30_000;

export interface HookStages {
  /** Return a deny reason to refuse a call. */
  preToolUse?: (call: ToolUseBlock, tool: BuiltinTool) => Promise<string | null | undefined>;
  /** May append extra tool_result meta. */
  postToolUse?: (call: ToolUseBlock, out: ToolOut) => Promise<Record<string, unknown> | undefined>;
}

/** Phase 4 collaborators — all optional; unit tests wire only what they need. */
export interface ToolPipeline {
  /** A second opinion before a risky call: a reason to refuse it, or null to let it run. */
  review?: (toolName: string, input: unknown) => Promise<string | null>;
  permissions?: PermissionEngine;
  hooks?: HookRunner;
  checkpointer?: TurnCheckpointer;
  spill?: SpillStore;
  store?: SessionStore;
  sessionId?: string;
}

export interface ExecuteCallsOptions {
  tools: BuiltinTool[];
  baseCtx: ToolContext;
  emit: EmitFn;
  hooks?: HookStages;
  parallelReads?: number;
  /** 1-based turn index — drives turn-level checkpoint ids (`t<turnId>`) */
  turnId?: number;
  pipeline?: ToolPipeline;
}

export interface ExecutedCall {
  call: ToolUseBlock;
  result: ToolResultBlock;
}

export interface ExecuteCallsOutcome {
  /** one result per unique call id, in tool-call order */
  results: ToolResultBlock[];
  inOrder: ExecutedCall[];
}

function truncate(text: string): string {
  if (text.length <= EXECUTED_RESULT_MAX_CHARS) return text;
  return text.slice(0, 15_000) + "\n\n[... " + (text.length - 22_000) + " chars truncated ...]\n" + text.slice(-7_000);
}

/** Workspace file/directory target of a call's input (checkpoint + guards). */
function targetPathOf(input: unknown): string | undefined {
  const i = (input ?? {}) as Record<string, unknown>;
  const raw = i.file_path ?? i.path ?? i.notebook_path ?? i.pattern;
  return typeof raw === "string" ? raw : undefined;
}

function cancelledResult(toolUseId: string, why: string): ToolResultBlock {
  return {
    kind: "tool_result",
    toolUseId,
    content: [{ kind: "text", text: why }],
    isError: true,
    meta: { cancelled: true },
  };
}

/**
 * Batching (spec 1 step 5): consecutive read-only calls form concurrent
 * batches up to parallelReads; any mutating call splits and runs its own
 * singleton batch; read-only calls after it start a new batch.
 */
export function partitionBatches(calls: ToolUseBlock[], tools: BuiltinTool[], parallelReads: number): ToolUseBlock[][] {
  const readonly = new Set(tools.filter((t) => t.isReadOnly).map((t) => t.name));
  const batches: ToolUseBlock[][] = [];
  let current: ToolUseBlock[] = [];
  const flush = () => {
    if (current.length > 0) {
      batches.push(current);
      current = [];
    }
  };
  for (const call of calls) {
    if (readonly.has(call.toolName) && current.length < parallelReads) {
      current.push(call);
    } else {
      flush();
      batches.push([call]);
    }
  }
  flush();
  return batches;
}

/** Executes every call; never throws — failures become isError tool_results. */
export async function executeToolCalls(
  calls: ToolUseBlock[],
  opts: ExecuteCallsOptions,
): Promise<ExecuteCallsOutcome> {
  const { tools, baseCtx, emit, hooks, pipeline, parallelReads = 6, turnId } = opts;
  const byName = new Map(tools.map((t) => [t.name, t]));

  // duplicate toolUseId within one assistant message: keep the first call,
  // reject the rest with an error result
  const first = new Map<string, ToolUseBlock>();
  const duplicateResults = new Map<string, ToolResultBlock>();
  for (const call of calls) {
    if (first.has(call.toolUseId)) {
      duplicateResults.set(call.toolUseId, {
        kind: "tool_result",
        toolUseId: call.toolUseId,
        content: [{ kind: "text", text: "Duplicate toolUseId \"" + call.toolUseId + "\" in the same turn; only the first call ran. Send unique ids." }],
        isError: true,
        meta: { duplicate_id: true },
      });
      continue;
    }
    first.set(call.toolUseId, call);
  }
  const orderedCalls = [...first.values()];
  const batches = partitionBatches(orderedCalls, tools, parallelReads);

  const assignments = new Map<string, ToolResultBlock>();
  for (const key of duplicateResults.keys()) assignments.set(key, duplicateResults.get(key)!);

  const pl = pipeline ?? {};
  for (const batch of batches) {
    const parallel = batch.length > 1;
    const runOne = async (call: ToolUseBlock): Promise<void> => {
      emit({ type: "tool_call.started", toolUseId: call.toolUseId, toolName: call.toolName });
      if (baseCtx.signal.aborted) {
        assignments.set(call.toolUseId, cancelledResult(call.toolUseId, "Cancelled before execution (turn aborted)."));
        return;
      }
      const tool = byName.get(call.toolName);
      if (!tool) {
        assignments.set(call.toolUseId, {
          kind: "tool_result",
          toolUseId: call.toolUseId,
          content: [{ kind: "text", text: "Unknown tool \"" + call.toolName + "\". Available: " + tools.map((t) => t.name).join(", ") }],
          isError: true,
          meta: { unknown_tool: true },
        });
        return;
      }
      let effectiveInput: unknown = call.input;

      /* 1. permission stage (deny rules / suspend-on-ask, spec 3) */
      if (pl?.permissions !== undefined) {
        let decision: { allowed: boolean; feedback?: string; updatedInput?: unknown; requestId?: string };
        try {
          decision = await pl.permissions.check({
            toolCallId: call.toolUseId,
            toolName: call.toolName,
            isReadOnly: tool.isReadOnly,
            input: effectiveInput,
          });
        } catch (e) {
          decision = { allowed: false, feedback: "permission engine crashed: " + (e as Error).message };
        }
        if (!decision.allowed) {
          const text = "Denied by permissions: " + (decision.feedback ?? "not allowed");
          assignments.set(call.toolUseId, {
            kind: "tool_result",
            toolUseId: call.toolUseId,
            content: [{ kind: "text", text }],
            isError: true,
            meta: { denied_by_permissions: true, feedback: decision.feedback },
          });
          if (decision.requestId !== undefined) {
            emit({
              type: "permission.resolved",
              requestId: decision.requestId,
              decision: "deny",
              toolUseId: call.toolUseId,
              source: pl.permissions.headlessAutoDeny === true ? "headless" : "user",
            });
          }
          pl.store?.logPermission(pl.sessionId ?? "", {
            request_id: decision.requestId ?? "perm-unknown-" + call.toolUseId,
            tool_call_id: call.toolUseId,
            tool: call.toolName,
            decision: "deny",
            feedback: decision.feedback,
          });
          void pl.hooks?.fire("PermissionDenied", { toolName: call.toolName, toolCallId: call.toolUseId, tool_input: effectiveInput }).catch(() => undefined);
          return;
        }
        if (decision.updatedInput !== undefined) effectiveInput = decision.updatedInput;
        pl.store?.logPermission(pl.sessionId ?? "", {
          request_id: decision.requestId ?? "perm-auto-" + call.toolUseId,
          tool_call_id: call.toolUseId,
          tool: call.toolName,
          decision: "allow",
        });
      }

      /* 2. legacy HookStages deny hook */
      if (hooks?.preToolUse) {
        let deny: string | null | undefined;
        try {
          deny = await hooks.preToolUse(call, tool);
        } catch (e) {
          deny = "preToolUse hook crashed: " + (e as Error).message;
        }
        if (deny) {
          assignments.set(call.toolUseId, {
            kind: "tool_result",
            toolUseId: call.toolUseId,
            content: [{ kind: "text", text: "Denied by preToolUse hook: " + deny }],
            isError: true,
            meta: { denied_by_hook: true },
          });
          return;
        }
      }

      /* 2b. PreToolUse hooks (runner): may block or mutate input */
      let hookContext: string[] = [];
      if (pl?.hooks !== undefined) {
        try {
          const pre = await pl.hooks.fire("PreToolUse", {
            toolName: call.toolName,
            toolCallId: call.toolUseId,
            tool_input: effectiveInput,
          });
          if (pre.blocked) {
            assignments.set(call.toolUseId, {
              kind: "tool_result",
              toolUseId: call.toolUseId,
              content: [{ kind: "text", text: "Denied by PreToolUse hook: " + (pre.reason ?? "blocked") }],
              isError: true,
              meta: { denied_by_hook: true, hook_reason: pre.reason },
            });
            return;
          }
          if (pre.updatedInput !== undefined) effectiveInput = pre.updatedInput;
          hookContext = pre.additionalContext;
        } catch (e) {
          hookContext = ["[PreToolUse hook crashed: " + (e as Error).message + "]"];
        }
      }

      /* 2c. the Reviewer's approval for risky calls */
      if (pl?.review !== undefined) {
        let refusal: string | null = null;
        try {
          refusal = await pl.review(call.toolName, effectiveInput);
        } catch { /* a reviewer that can't be reached doesn't block the work */ }
        if (refusal !== null) {
          assignments.set(call.toolUseId, {
            kind: "tool_result",
            toolUseId: call.toolUseId,
            content: [{ kind: "text", text: "Refused by the Reviewer: " + refusal + ". Find another way, or ask the user." }],
            isError: true,
            meta: { denied_by_reviewer: true },
          });
          return;
        }
      }

      /* 3. zod validation */
      const parsed = tool.parse(effectiveInput);
      if (!parsed.ok) {
        assignments.set(call.toolUseId, {
          kind: "tool_result",
          toolUseId: call.toolUseId,
          content: [{ kind: "text", text: "Invalid input for " + tool.name + ": " + parsed.message }],
          isError: true,
          meta: { validation_error: true },
        });
        return;
      }

      /* 4. checkpoint snapshot before any mutating execute (spec 1 step 4.3) */
      if (pl?.checkpointer !== undefined && !tool.isReadOnly && turnId !== undefined) {
        try {
          const entry = pl.checkpointer.snapshotCall(turnId, targetPathOf(effectiveInput));
          emit({
            type: "checkpoint.created",
            sessionId: pl.checkpointer.sessionId,
            ckptId: "t" + turnId,
            turnId,
            file: entry?.path ?? null,
            note: entry?.skipped,
          });
        } catch (e) {
          // snapshot failure must NOT block the tool (spec 11: surfaced as meta)
          hookContext.push("[checkpoint snapshot failed: " + (e as Error).message + "]");
        }
      }

      /* 5. execute */
      // Elicitation/ElicitationResult bracket the one tool that asks the user
      // something. A broken hook never blocks the question.
      const elicitation = call.toolName === "AskUser" && pl?.hooks !== undefined;
      if (elicitation && pl?.hooks !== undefined) {
        const input = typeof effectiveInput === "object" && effectiveInput !== null && !Array.isArray(effectiveInput)
          ? (effectiveInput as Record<string, unknown>)
          : {};
        try {
          await pl.hooks.fire("Elicitation", {
            toolName: call.toolName,
            toolCallId: call.toolUseId,
            tool_input: effectiveInput,
            message: typeof input.question === "string" && input.question !== ""
              ? input.question
              : "The agent asked the user a question",
          });
        } catch { /* a broken hook never blocks the question */ }
      }
      pl.store?.upsertToolCall(pl.sessionId ?? "", call.toolUseId, {
        tool: call.toolName,
        input: effectiveInput,
        state: "running",
      });
      let out: ToolOut;
      try {
        // per-call context: AskUser/Task read extra.toolCallId to tag their
        // suspension/request events (spec 5/12)
        const callCtx: ToolContext = {
          ...baseCtx,
          extra: { ...baseCtx.extra, toolCallId: call.toolUseId },
        };
        out = await tool.execute(parsed.args, callCtx);
      } catch (e) {
        const err = e as Error;
        const stackHead = typeof err.stack === "string" ? err.stack.slice(0, 2000) : String(err);
        out = { text: "Tool crashed: " + err.message + "\n[stack head]\n" + stackHead, isError: true, meta: { crashed: true } };
        pl.store?.upsertToolCall(pl.sessionId ?? "", call.toolUseId, {
          tool: call.toolName,
          state: "failed",
          error: err.message,
          output: { text: out.text.slice(0, 2000), isError: true },
          finished_at: Date.now(),
        });
      }

      if (elicitation && pl?.hooks !== undefined) {
        try {
          await pl.hooks.fire("ElicitationResult", {
            toolName: call.toolName,
            toolCallId: call.toolUseId,
            message: out.text.slice(0, 2000),
            reason: out.isError ? "error" : "answered",
          });
        } catch { /* a broken hook never blocks the turn */ }
      }

      /* 6. spill or truncate oversized output */
      let text = out.text;
      if (text.length > EXECUTED_RESULT_MAX_CHARS && pl?.spill !== undefined) {
        const info = pl.spill.write(call.toolUseId, call.toolName, text);
        text = spilledExcerpt(text, info, call.toolName);
        out.meta = { ...(out.meta ?? {}), spilled: true, spill_path: info.file, spill_lines: info.lines };
      } else {
        text = truncate(text);
      }

      /* 7. PostToolUse hooks (annotations) */
      if (pl?.hooks !== undefined) {
        try {
          const post = await pl.hooks.fire("PostToolUse", {
            toolName: call.toolName,
            toolCallId: call.toolUseId,
            tool_input: effectiveInput,
            output: { text: out.text.slice(0, 2000), isError: out.isError === true },
          });
          hookContext = hookContext.concat(post.additionalContext);
          if (out.isError === true) {
            const failed = await pl.hooks.fire("PostToolUseFailure", {
              toolName: call.toolName,
              toolCallId: call.toolUseId,
              tool_input: effectiveInput,
              output: { text: out.text.slice(0, 2000), isError: true },
            });
            hookContext = hookContext.concat(failed.additionalContext);
          }
        } catch (e) {
          hookContext.push("[PostToolUse hook crashed: " + (e as Error).message + "]");
        }
      }
      if (hooks?.postToolUse) {
        try {
          const extra = await hooks.postToolUse(call, out);
          if (extra) out.meta = { ...(out.meta ?? {}), ...extra };
        } catch { /* hook failures never break the tool result */ }
      }
      out.meta = hookContext.length > 0 ? { ...(out.meta ?? {}), hook_context: hookContext } : out.meta;

      const content: ToolResultBlock["content"] = [{ kind: "text", text }];
      if (out.image) content.push({ kind: "image", mediaType: out.image.mediaType, data64: out.image.data64 });
      assignments.set(call.toolUseId, {
        kind: "tool_result",
        toolUseId: call.toolUseId,
        content,
        isError: out.isError,
        meta: out.meta,
      });
      pl.store?.upsertToolCall(pl.sessionId ?? "", call.toolUseId, {
        tool: call.toolName,
        state: out.isError ? "failed" : "done",
        input: effectiveInput,
        output: { text: out.text.slice(0, 4000), isError: out.isError === true },
        finished_at: Date.now(),
      });
    };
    if (parallel) await Promise.all(batch.map((c: ToolUseBlock) => runOne(c)));
    else for (const c of batch) await runOne(c);

    for (const call of batch) {
      const result = assignments.get(call.toolUseId)!;
      const chars = result.content.reduce((s, c) => s + (c.kind === "text" ? c.text.length : 0), 0);
      emit({
        type: "tool_result.recorded",
        toolUseId: call.toolUseId,
        toolName: call.toolName,
        isError: result.isError === true,
        chars,
      });
    }
  }

  const results: ToolResultBlock[] = [];
  const inOrder: ExecutedCall[] = [];
  for (const call of calls) {
    const result = assignments.get(call.toolUseId);
    if (result) {
      results.push(result);
      inOrder.push({ call, result });
    }
  }
  // de-dup (duplicate ids would repeat) while preserving order
  const seenIds = new Set<string>();
  const unique: ExecutedCall[] = [];
  for (const entry of inOrder) {
    if (!seenIds.has(entry.call.toolUseId)) {
      seenIds.add(entry.call.toolUseId);
      unique.push(entry);
    }
  }
  const uniqueResults = unique.map((e) => e.result);
  return { results: uniqueResults, inOrder: unique };
}

/** Builds the tool_result user message that follows a tool-using turn. */
export function resultsAsUserMessage(idBase: string, results: ToolResultBlock[]) {
  return { id: idBase, role: "user" as const, blocks: results };
}
