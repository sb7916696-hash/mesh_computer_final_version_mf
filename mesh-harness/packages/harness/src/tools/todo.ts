/**
 * TodoWrite (master §7.2): replaces the session's structured todo list and
 * emits `todos.updated` on EVERY invocation. Session state only (never a
 * mutating file tool): persists via the SessionStore when one is attached,
 * otherwise requires the extra.onTodos channel. More than one in_progress is
 * a warning (not an error).
 */
import { z } from "zod";
import { defineTool, errorOut, textOut, type ToolContext } from "./registry.js";
import type { SessionStore, TodoItem, TodoStatus } from "../sessions/sqlite-store.js";

const TodoStatusSchema = z.enum(["pending", "in_progress", "completed"]);
const PrioritySchema = z.enum(["high", "medium", "low"]);

const TodoSchema = z.object({
  id: z.string().min(1).optional(),
  content: z.string().min(1).max(500),
  activeForm: z.string().min(1).max(200).optional(),
  status: TodoStatusSchema,
  priority: PrioritySchema.optional(),
});

export const TodoWriteParams = z.object({
  todos: z.array(TodoSchema).max(50),
});

export interface TodoExtraShape {
  store?: SessionStore;
  sessionId?: string;
  onTodos?: (items: TodoItem[]) => void;
}

function todoExtra(ctx: ToolContext): TodoExtraShape {
  return (ctx.extra ?? {}) as TodoExtraShape;
}

export const todoTool = defineTool({
  name: "TodoWrite",
  description:
    "Replace the session's structured todo list. Each item: id (optional), content, " +
    "activeForm (optional imperative form), status: pending|in_progress|completed, priority: high|medium|low. " +
    "Keep exactly one in_progress at a time; the list replaces the previous one.",
  isReadOnly: false,
  parameters: TodoWriteParams,
  async execute(input, ctx) {
    const extra = todoExtra(ctx);
    const parsedTodos = TodoWriteParams.safeParse(input ?? {});
    if (!parsedTodos.success) {
      return errorOut("Invalid TodoWrite input: " + parsedTodos.error.issues.slice(0, 4).map((i) => i.path.join(".") + ": " + i.message).join("; "));
    }
    const items: TodoItem[] = parsedTodos.data.todos.map((t, i) => ({
      id: t.id ?? "t" + (i + 1),
      content: t.activeForm !== undefined ? t.activeForm + " — " + t.content : t.content,
      status: t.status as TodoStatus,
      priority: t.priority ?? "medium",
      seq: i,
    }));
    const inProgressCount = items.filter((t) => t.status === "in_progress").length;
    const warn = inProgressCount > 1
      ? "Keep exactly one in_progress item at a time (" + inProgressCount + " set)."
      : null;

    if (extra.store !== undefined && extra.sessionId !== undefined) {
      extra.store.setTodos(extra.sessionId, items);
    } else if (extra.onTodos === undefined) {
      return errorOut("TodoWrite has no session channel attached (store/sessionId or onTodos).");
    }
    try {
      extra.onTodos?.(items);
    } catch { /* subscribers must not break the tool */ }
    return textOut(
      (items.length === 0
        ? "Todo list cleared."
        : "Todo list updated (" + items.length + " item" + (items.length === 1 ? "" : "s") + "): "
          + items.map((t) => "[" + t.status + "] " + t.content).join("\n"))
      + (warn !== null ? "\n" + warn : ""),
    );
  },
});
