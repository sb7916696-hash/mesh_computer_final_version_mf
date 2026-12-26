/**
 * Per-tool title/target extraction (spec 16: "primary target" line).
 * Unknown tools degrade to their first non-empty argument instead of crashing.
 */
import { displayPath } from "./format";

export type ToolKind =
  | "file"
  | "terminal"
  | "search"
  | "globe"
  | "task"
  | "todo"
  | "question"
  | "step"
  | "generic";

export function asRecord(value: unknown): Record<string, unknown> {
  return value !== null && typeof value === "object" ? (value as Record<string, unknown>) : {};
}

function text(value: unknown): string {
  return typeof value === "string" ? value : "";
}

function firstLine(value: string, max = 120): string {
  const line = value.split("\n")[0] ?? "";
  return line.length > max ? line.slice(0, max - 1) + "…" : line;
}

export function toolKind(name: string): ToolKind {
  switch (name) {
    case "Read":
    case "Write":
    case "Edit":
    case "MultiEdit":
    case "NotebookEdit":
      return "file";
    case "Bash":
    case "BashOutput":
    case "KillShell":
      return "terminal";
    case "Glob":
    case "Grep":
      return "search";
    case "WebFetch":
    case "WebSearch":
      return "globe";
    case "Task":
      return "task";
    case "TodoWrite":
      return "todo";
    case "AskUser":
      return "question";
    case "ExitPlanMode":
      return "step";
    default:
      return "generic";
  }
}

/** Single-line card subtitle: path, command head, pattern, url, question… */
export function primaryTarget(name: string, input: unknown, workspace: string | null): string {
  const record = asRecord(input);
  switch (name) {
    case "Read":
    case "Write":
    case "Edit":
    case "MultiEdit":
    case "NotebookEdit": {
      const path = text(record.file_path);
      return path === "" ? "" : displayPath(path, workspace);
    }
    case "Bash":
      return firstLine(text(record.command));
    case "Glob":
      return text(record.pattern);
    case "Grep": {
      const pattern = text(record.pattern);
      const path = text(record.path);
      return path === "" ? pattern : pattern + "  in " + displayPath(path, workspace);
    }
    case "WebFetch": {
      const url = text(record.url);
      try {
        const parsed = new URL(url);
        return parsed.host + parsed.pathname;
      } catch {
        return url;
      }
    }
    case "WebSearch":
      return text(record.query);
    case "Task":
      return text(record.description) || text(record.subagent_type);
    case "TodoWrite": {
      const todos = Array.isArray(record.todos) ? record.todos : [];
      return todos.length + (todos.length === 1 ? " item" : " items");
    }
    case "AskUser":
      return firstLine(text(record.question), 90);
    case "ExitPlanMode":
      return "plan ready for review";
    default: {
      for (const value of Object.values(record)) {
        if (typeof value === "string" && value.trim() !== "") return firstLine(value, 90);
      }
      return "";
    }
  }
}

/**
 * Target for a call whose arguments are still streaming: the path usually
 * arrives first, so it can be shown before the JSON is complete.
 */
export function targetFromPartialArgs(rawArgs: string, workspace: string | null): string {
  const path = /"file_path"\s*:\s*"((?:[^"\\]|\\.)*)"/.exec(rawArgs)?.[1];
  if (path === undefined) return "";
  return displayPath(path.replace(/\\\\/g, "\\"), workspace);
}

/**
 * Compact metadata for the collapsed card: values that are cheap to show
 * without expanding (limits, flags, counts).
 */
export function toolMeta(name: string, input: unknown): string[] {
  const record = asRecord(input);
  const out: string[] = [];
  if (name === "Read") {
    const offset = typeof record.offset === "number" ? record.offset : null;
    const limit = typeof record.limit === "number" ? record.limit : null;
    if (offset !== null || limit !== null) {
      out.push((offset ?? 1) + "…" + (limit !== null ? (offset ?? 1) + limit - 1 : ""));
    }
  }
  if (name === "Edit" && record.replace_all === true) out.push("all occurrences");
  if (name === "Grep") {
    if (record.case_insensitive === true) out.push("-i");
    if (typeof record.glob === "string" && record.glob !== "") out.push(record.glob);
  }
  if (name === "Bash") {
    if (typeof record.timeout === "number") out.push(Math.round(record.timeout / 1000) + "s timeout");
    if (typeof record.description === "string" && record.description !== "") {
      out.push(record.description);
    }
  }
  return out;
}
