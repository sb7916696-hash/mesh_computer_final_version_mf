/**
 * Task handoff: what the next model needs to continue a task another model started.
 *
 * Built from the real record (the conversation's tool calls and their results, the todo list, the
 * files on disk), never from a model's own summary, so it can't be wrong in the way a summary can.
 * It is saved before the model changes, and rendered into the next model's request as an explicit
 * "you are continuing" note.
 *
 * What it can and can't know:
 *  - Files changed by Write / Edit / NotebookEdit are known exactly. A shell command may also have
 *    created, changed or deleted files; that is listed as a known issue, and the note tells the next
 *    model to check the folder, not assume.
 *  - Acceptance criteria are not invented: the objective is the user's own words.
 *  - Git branch and commit are left out (not collected here), not guessed.
 */
import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import type { CanonicalMessage, ToolResultBlock, ToolUseBlock } from "@harness-studio/shared";
import type { TodoItem } from "../sessions/sqlite-store.js";

export const HANDOFF_SCHEMA_VERSION = 1;

export interface TaskHandoff {
  schemaVersion: number;
  taskId: string;
  sessionId: string;
  createdAt: number;
  from: { providerId: string; modelId: string } | null;
  to: { providerId: string; modelId: string } | null;
  reason: string;
  /** The user's own words for the task in progress. */
  objective: string;
  acceptanceCriteria: string[];
  workspace: { root: string };
  plan: { completed: string[]; inProgress: string[]; pending: string[] };
  modifiedFiles: Array<{ path: string; status: "written" | "edited" | "failed"; contentHash?: string; toolCallId: string }>;
  tests: Array<{ command: string; result: "passed" | "failed"; toolCallId: string }>;
  /** Every tool call of this task, in order: nothing completed is run again. */
  toolLedger: Array<{ toolCallId: string; tool: string; inputHash: string; completed: boolean; failed: boolean }>;
  completedSideEffects: string[];
  knownIssues: string[];
  nextActions: string[];
  summary: string;
}

const MUTATING_FILE = new Set(["Write", "Edit", "NotebookEdit"]);
const TEST_COMMAND = /\b(?:test|tests|vitest|jest|pytest|mocha|phpunit|rspec)\b|cargo (?:test|build)|go (?:test|build)|npm (?:run )?(?:test|build|lint)|pnpm (?:run )?(?:test|build|lint)|yarn (?:test|build|lint)|\btsc\b|eslint|ruff|mypy/i;

const hash = (value: unknown): string => crypto.createHash("sha256").update(JSON.stringify(value ?? null)).digest("hex").slice(0, 16);

/** Text of a user message that is the user's own request (not tool results, not a harness note). */
function ownText(m: CanonicalMessage): string {
  if (m.role !== "user" || m.blocks.some((b) => b.kind === "tool_result")) return "";
  return m.blocks.flatMap((b) => (b.kind === "text" ? [b.text] : [])).join("\n").replace(/<harness_reminder>[\s\S]*?<\/harness_reminder>/g, "").replace(/<hook_feedback>[\s\S]*?<\/hook_feedback>/g, "").trim();
}

/** Where the current task starts: the user's latest own message. */
function taskStart(history: CanonicalMessage[]): number {
  for (let i = history.length - 1; i >= 0; i--) if (ownText(history[i]!) !== "") return i;
  return 0;
}

function contentHashOf(root: string, file: string): string | undefined {
  try {
    const full = path.isAbsolute(file) ? file : path.join(root, file);
    const stat = fs.statSync(full);
    if (!stat.isFile() || stat.size > 5 * 1024 * 1024) return undefined;
    return crypto.createHash("sha256").update(fs.readFileSync(full)).digest("hex").slice(0, 16);
  } catch {
    return undefined;
  }
}

export interface BuildHandoffInput {
  taskId?: string;
  sessionId: string;
  history: CanonicalMessage[];
  todos?: TodoItem[];
  workspaceRoot: string;
  from?: { providerId: string; modelId: string } | null;
  to?: { providerId: string; modelId: string } | null;
  reason: string;
  now?: number;
}

/** True when the task has already done something: a handoff before that has nothing to carry. */
export function hasWorkSoFar(history: CanonicalMessage[]): boolean {
  return history.slice(taskStart(history)).some((m) => m.blocks.some((b) => b.kind === "tool_use"));
}

export function buildHandoff(input: BuildHandoffInput): TaskHandoff {
  const start = taskStart(input.history);
  const task = input.history.slice(start);
  const results = new Map<string, ToolResultBlock>();
  for (const m of task) for (const b of m.blocks) if (b.kind === "tool_result") results.set(b.toolUseId, b);
  const calls: ToolUseBlock[] = task.flatMap((m) => m.blocks.filter((b): b is ToolUseBlock => b.kind === "tool_use"));

  const toolLedger = calls.map((c) => {
    const r = results.get(c.toolUseId);
    return { toolCallId: c.toolUseId, tool: c.toolName, inputHash: hash(c.input), completed: r !== undefined, failed: r?.isError === true };
  });

  const modifiedFiles: TaskHandoff["modifiedFiles"] = [];
  const tests: TaskHandoff["tests"] = [];
  const completedSideEffects: string[] = [];
  for (const c of calls) {
    const r = results.get(c.toolUseId);
    const args = (c.input ?? {}) as Record<string, unknown>;
    if (MUTATING_FILE.has(c.toolName)) {
      const file = String(args.file_path ?? args.notebook_path ?? args.path ?? "?");
      const failed = r === undefined || r.isError === true;
      const hashed = failed ? undefined : contentHashOf(input.workspaceRoot, file);
      modifiedFiles.push({ path: file, status: failed ? "failed" : c.toolName === "Write" ? "written" : "edited", toolCallId: c.toolUseId, ...(hashed !== undefined ? { contentHash: hashed } : {}) });
      if (!failed) completedSideEffects.push(c.toolName + " " + file);
    } else if (c.toolName === "Bash") {
      const command = String(args.command ?? "");
      if (TEST_COMMAND.test(command) && r !== undefined) tests.push({ command: command.slice(0, 200), result: r.isError === true ? "failed" : "passed", toolCallId: c.toolUseId });
      if (r !== undefined && r.isError !== true) completedSideEffects.push("Bash: " + command.slice(0, 120));
    }
  }

  const todos = input.todos ?? [];
  const plan = {
    completed: todos.filter((t) => t.status === "completed").map((t) => t.content),
    inProgress: todos.filter((t) => t.status === "in_progress").map((t) => t.content),
    pending: todos.filter((t) => t.status === "pending").map((t) => t.content),
  };

  const unanswered = toolLedger.filter((l) => !l.completed).map((l) => l.tool);
  const knownIssues: string[] = [];
  if (calls.some((c) => c.toolName === "Bash")) knownIssues.push("Shell commands ran in this task and may have created, changed or deleted files that are not listed here. Check the folder.");
  if (unanswered.length > 0) knownIssues.push("These calls have no result recorded (" + unanswered.join(", ") + "): check whether they took effect before repeating them.");
  for (const f of modifiedFiles) if (f.status === "failed") knownIssues.push("The change to " + f.path + " failed.");
  for (const t of tests) if (t.result === "failed") knownIssues.push("Failing: " + t.command);

  const nextActions = [...plan.inProgress, ...plan.pending];
  const objective = ownText(input.history[start] ?? { id: "", role: "user", blocks: [] }).slice(0, 1_500);
  const summary =
    calls.length + " tool call(s) so far, " + completedSideEffects.length + " completed change(s), " +
    tests.length + " test/build run(s)" + (tests.some((t) => t.result === "failed") ? " (some failing)" : "") + ".";

  return {
    schemaVersion: HANDOFF_SCHEMA_VERSION,
    taskId: input.taskId ?? "task-" + hash([input.sessionId, objective]),
    sessionId: input.sessionId,
    createdAt: input.now ?? Date.now(),
    from: input.from ?? null,
    to: input.to ?? null,
    reason: input.reason,
    objective,
    acceptanceCriteria: [],
    workspace: { root: input.workspaceRoot },
    plan,
    modifiedFiles,
    tests,
    toolLedger,
    completedSideEffects,
    knownIssues,
    nextActions,
    summary,
  };
}

/** The note the next model reads. Compact: the file list and ledger are capped. */
export function renderHandoff(h: TaskHandoff): string {
  const lines: string[] = [
    "You are continuing an existing task that another model started" + (h.reason !== "" ? " (" + h.reason.slice(0, 160) + ")" : "") + ". Do not repeat completed work.",
    "First check the actual state of the workspace against this record, then resume from the next pending step.",
    "",
    "Task (the user's words): " + h.objective,
    "Progress: " + h.summary,
  ];
  if (h.plan.completed.length + h.plan.inProgress.length + h.plan.pending.length > 0) {
    lines.push("Plan:");
    for (const t of h.plan.completed) lines.push("  [done] " + t);
    for (const t of h.plan.inProgress) lines.push("  [in progress] " + t);
    for (const t of h.plan.pending) lines.push("  [pending] " + t);
  }
  if (h.modifiedFiles.length > 0) {
    lines.push("Files changed by the previous model (verify before relying on them):");
    for (const f of h.modifiedFiles.slice(0, 30)) lines.push("  - " + f.path + " (" + f.status + ")");
    if (h.modifiedFiles.length > 30) lines.push("  - … and " + (h.modifiedFiles.length - 30) + " more");
  }
  if (h.tests.length > 0) {
    lines.push("Test and build runs:");
    for (const t of h.tests.slice(-8)) lines.push("  - " + t.result + ": " + t.command);
  }
  if (h.completedSideEffects.length > 0) lines.push("Already done, so do not run it again: " + h.completedSideEffects.slice(-25).join("; "));
  if (h.knownIssues.length > 0) {
    lines.push("Known issues:");
    for (const i of h.knownIssues.slice(0, 8)) lines.push("  - " + i);
  }
  if (h.nextActions.length > 0) lines.push("Next: " + h.nextActions.slice(0, 5).join("; "));
  return lines.join("\n");
}
