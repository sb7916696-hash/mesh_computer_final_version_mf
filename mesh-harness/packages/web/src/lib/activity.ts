/**
 * What the agent is doing right now, derived from the live transcript. The
 * activity bar and tool cards both read this, so the animation always matches
 * the work: a quill for writing, a ring for thinking, and so on.
 */
import type { TranscriptPart } from "./parts";
import { primaryTarget, targetFromPartialArgs } from "./tool-meta";

export type ActivityKind =
  | "thinking"
  | "responding"
  | "writing"
  | "editing"
  | "reading"
  | "searching"
  | "terminal"
  | "web"
  | "delegating"
  | "planning"
  | "waiting"
  | "compacting"
  | "tool";

export interface Activity {
  kind: ActivityKind;
  label: string;
  /** file, command or query the activity is about ("" when none) */
  target: string;
}

const THINKING_LABELS = ["Thinking", "Reasoning", "Weighing options", "Working it out", "Connecting the dots"];

/** Slowly rotating label so a long wait still reads as progress. */
export function thinkingLabel(elapsedMs: number): string {
  return THINKING_LABELS[Math.floor(elapsedMs / 4000) % THINKING_LABELS.length] ?? "Thinking";
}

export function activityKindForTool(name: string): ActivityKind {
  switch (name) {
    case "Write":
    case "NotebookEdit":
      return "writing";
    case "Edit":
    case "MultiEdit":
      return "editing";
    case "Read":
    case "Skill":
      return "reading";
    case "Glob":
    case "Grep":
      return "searching";
    case "Bash":
    case "BashOutput":
    case "KillShell":
      return "terminal";
    case "WebFetch":
    case "WebSearch":
    case "Browser":
      return "web";
    case "Task":
      return "delegating";
    case "TodoWrite":
    case "ExitPlanMode":
      return "planning";
    case "AskUser":
      return "waiting";
    default:
      return "tool";
  }
}

const TOOL_LABELS: Record<ActivityKind, string> = {
  thinking: "Thinking",
  responding: "Writing a reply",
  writing: "Writing",
  editing: "Editing",
  reading: "Reading",
  searching: "Searching",
  terminal: "Running",
  web: "Browsing",
  delegating: "Delegating to a subagent",
  planning: "Planning",
  waiting: "Waiting for you",
  compacting: "Compacting context",
  tool: "Using a tool",
};

export interface ActivityInput {
  parts: TranscriptPart[];
  busy: boolean;
  approvals: number;
  questions: number;
  plans: number;
  workspace: string | null;
}

export function deriveActivity(input: ActivityInput): Activity | null {
  if (!input.busy) return null;
  if (input.approvals + input.questions + input.plans > 0) {
    return { kind: "waiting", label: TOOL_LABELS.waiting, target: "" };
  }
  for (let i = input.parts.length - 1; i >= 0; i--) {
    const part = input.parts[i];
    if (part === undefined) continue;
    if (part.kind === "tool") {
      if (part.state !== "running" && part.state !== "streaming" && part.state !== "waiting") break;
      const kind = activityKindForTool(part.name);
      return {
        kind,
        label: kind === "tool" ? part.name : TOOL_LABELS[kind],
        target: primaryTarget(part.name, part.input, input.workspace) || targetFromPartialArgs(part.rawArgs, input.workspace),
      };
    }
    if (part.kind === "thinking" && part.live) return { kind: "thinking", label: TOOL_LABELS.thinking, target: "" };
    if (part.kind === "text" && part.live) return { kind: "responding", label: TOOL_LABELS.responding, target: "" };
    if (part.kind === "notice" && part.text.startsWith("Compacting")) {
      return { kind: "compacting", label: TOOL_LABELS.compacting, target: "" };
    }
    if (part.kind === "text" || part.kind === "thinking" || part.kind === "user") break;
  }
  return { kind: "thinking", label: TOOL_LABELS.thinking, target: "" };
}
