/**
 * AskUser tool (master §7.2 / spec 12-adjacent): suspends the looping turn for
 * one interactive question card. Selections + optional free text return as a
 * structured tool_result. Without an engine (headless without UI) → structured
 * error result so the model proceeds without dead-waiting.
 */
import { z } from "zod";
import { defineTool, errorOut, textOut, type BuiltinTool, type ToolContext } from "./registry.js";
import type { QuestionEngine } from "../loop/questions.js";

const AskUserInput = z.object({
  question: z.string().min(1).max(4_000),
  options: z.array(z.string().min(1).max(500)).max(8).default([]),
  multiple: z.boolean().optional(),
  freeTextLabel: z.string().min(1).max(200).nullish(),
  allowFreeText: z.boolean().optional(),
});

export function askUserTool(): BuiltinTool {
  return defineTool({
    name: "AskUser",
    description:
      "Ask the user one focused question (choice list, optional multi-select, optional free text) when a decision " +
      "genuinely needs their input. The turn pauses until they answer. Prefer acting directly when you can.",
    isReadOnly: true,
    parameters: AskUserInput,
    async execute(input, ctx: ToolContext) {
      const a = AskUserInput.parse(input);
      const options = a.options ?? [];
      if (options.length === 0 && !a.allowFreeText) {
        return errorOut("AskUser needs options: [...] or allowFreeText: true — an empty question cannot be answered.");
      }
      const engine = ctx.extra?.questions as QuestionEngine | undefined;
      if (!engine) {
        return errorOut("Interactive question UI is not available in this run. Decide yourself and continue.");
      }
      const toolCallId = typeof ctx.extra?.toolCallId === "string" ? ctx.extra.toolCallId : "unknown";
      const answers = await engine.ask(toolCallId, {
        question: a.question,
        options,
        multiple: a.multiple === true,
        freeText: a.allowFreeText ? (a.freeTextLabel ?? "Other (free text)") : null,
      }, ctx.signal);
      if (answers === null) {
        // aborted turn keeps history consistent (never dangling); cancellation
        // is not an error condition (spec: resumable, self-correcting)
        return textOut("Question cancelled: nobody can answer right now, either because the turn was stopped or this run is non-interactive. Continue without waiting, using your best judgment, and say what you assumed.", false);
      }
      const parts: string[] = [];
      if (answers.selections.length > 0) parts.push("selections: " + answers.selections.join(" | "));
      if (answers.freeText !== undefined) parts.push("free text: " + answers.freeText);
      return textOut("User answered: " + parts.join("; "));
    },
  });
}
