/**
 * Task tool (spec 5 / master §7.2): spawns an isolated child agent loop.
 * The agent-loop provides the runner via ctx.extra.runChild — this tool only
 * shapes input validation + the ≤8k-char summary result contract.
 */
import { z } from "zod";
import { defineTool, errorOut, type BuiltinTool, type ToolContext } from "./registry.js";

export interface ChildRunResult {
  text: string;
  turnsUsed: number;
  aborted: boolean;
  error?: string;
}

export interface ChildRunner {
  run(
    input: { subagentType: string; description: string; prompt: string; model?: string },
    parentToolCallId: string,
    signal: AbortSignal,
  ): Promise<ChildRunResult>;
}

const TaskInput = z.object({
  subagentType: z.string().min(1).max(128),
  description: z.string().min(1).max(256),
  prompt: z.string().min(1).max(100_000),
  model: z.string().max(256).optional(),
});

export function availableAgentHint(getDefs: () => Array<{ name: string }>): string {
  const ids = getDefs().map((d) => d.name);
  return ids.length > 0 ? "Available: " + ids.join(", ") : "No agents are registered.";
}

export function taskTool(_getDefs: () => Array<{ name: string }>): BuiltinTool {
  return defineTool({
    name: "Task",
    description:
      "Delegate a self-contained subtask to an isolated subagent run (own context, own turn budget; only a concise " +
      "report returns to you). Prefer explore for codebase research, plan for architectural proposals, " +
      "general-purpose for multi-step execution.",
    // Task drives its child loop; a child may mutate → never batched
    isReadOnly: false,
    parameters: TaskInput,
    async execute(input, ctx: ToolContext) {
      const a = TaskInput.parse(input);
      const runner = (ctx.extra as { runChild?: ChildRunner } | undefined)?.runChild;
      if (runner === undefined) {
        return errorOut("Task tool is unavailable: no subagent runner is wired in this run.");
      }
      const parentToolCallId = typeof (ctx.extra as { toolCallId?: unknown } | undefined)?.toolCallId === "string"
        ? (ctx.extra as { toolCallId: string }).toolCallId
        : "unknown";
      const r = await runner.run({ subagentType: a.subagentType, description: a.description, prompt: a.prompt, model: a.model }, parentToolCallId, ctx.signal);
      if (r.error !== undefined && r.text === "") {
        return errorOut(r.error);
      }
      let text = r.text;
      if (text.length > 8_000) text = text.slice(0, 8_000) + "\n\n[subagent report truncated at 8,000 chars]";
      const meta: Record<string, unknown> = { subagent: a.subagentType, turnsUsed: r.turnsUsed };
      if (r.error !== undefined) meta.subagent_note = r.error;
      if (r.aborted) meta.aborted = true;
      return { text, isError: false, meta };
    },
  });
}
