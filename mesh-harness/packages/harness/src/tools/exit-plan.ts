/**
 * ExitPlanMode tool (spec 12 / master §7.2): the plan mode terminal action.
 * Submits a structured Markdown implementation plan and SUSPENDS the turn the
 * same way a permission ask does; the user approves (optionally editing the
 * plan text — the edited version is what approval carries), rejects with
 * feedback, or closes the card (keep planning). Called outside plan mode →
 * structured error, no suspension.
 */
import { z } from "zod";
import { defineTool, errorOut, textOut, type BuiltinTool, type ToolContext } from "./registry.js";
import type { PlanApprovalEngine, PlanVerdict } from "../loop/questions.js";

const ExitPlanModeInput = z.object({ plan: z.string().min(1).max(50_000) });

export function exitPlanTool(): BuiltinTool {
  return defineTool({
    name: "ExitPlanMode",
    description:
      "Submit your implementation plan (Markdown) for user review. Only available in plan mode. After approval " +
      "a new turn starts in the chosen execution mode with the plan injected; on rejection you remain in plan mode and should revise.",
    isReadOnly: true,
    parameters: ExitPlanModeInput,
    async execute(input, ctx: ToolContext) {
      const { plan } = ExitPlanModeInput.parse(input);
      const engine = ctx.extra?.planEngine as PlanApprovalEngine | undefined;
      const mode = ctx.extra?.mode as string | undefined;
      if (engine === undefined) {
        return errorOut("Plan approval UI is not available in this run; present the plan as text instead.");
      }
      if (mode !== "plan") {
        return errorOut("ExitPlanMode works only in plan mode (current mode: " + String(mode ?? "unknown") + "). Nothing was submitted.");
      }
      const toolCallId = typeof ctx.extra?.toolCallId === "string" ? ctx.extra.toolCallId : "unknown";
      const verdict: PlanVerdict | null = await engine.request(toolCallId, plan, ctx.signal);
      if (verdict === null) {
        return textOut("Approval card closed without deciding (keep planning). Revise or resubmit the plan.", false);
      }
      switch (verdict.kind) {
        case "approve":
          return textOut(
            "Plan approved. Execution will run in \"" + verdict.proceedMode + "\" mode" +
            (verdict.editedPlan !== undefined && verdict.editedPlan !== plan ? "; the user edited your plan — the edited version is authoritative." : "."),
          );
        case "reject":
          return textOut("Plan rejected. Feedback: " + verdict.feedback, false);
        case "keep_planning":
          return textOut("Approval card dismissed; continue planning or resubmit.", false);
      }
    },
  });
}
