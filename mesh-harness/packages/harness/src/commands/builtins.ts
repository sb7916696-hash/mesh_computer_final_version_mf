/**
 * Built-in slash commands (spec 7 / master §7.4): execute engine-side.
 * Handlers receive a CommandRuntime bag of optional session collaborators;
 * anything not wired in the current surface degrades to a clear message
 * instead of failing (headless runs have no UI pickers, for example).
 */
import { parseLoopArgs } from "../schedules.js";

export interface CommandRuntime {
  /** combined catalog (built-ins + custom + MCP) for /help */
  catalog?: () => Array<{ name: string; description: string; source: string; usage?: string }>;
  /** /clear — reset the in-memory conversation (persisted history kept) */
  clear?: () => string;
  /** /loop — repeat a prompt on an interval; null stops it, undefined asks what is running */
  loop?: (request: { intervalMs: number; prompt: string } | null | undefined) => string;
  /** /compact [focus] — manual compaction */
  compact?: (focus?: string) => Promise<string> | string;
  /** /model [provider/model] — direct switch or picker */
  model?: (target?: string) => Promise<string> | string;
  /** /agents — list subagents incl. custom */
  agents?: () => string;
  /** /permissions — current rules/modes */
  permissions?: () => string;
  /** /mcp — server health + tools/resources/prompts */
  mcp?: () => string;
  /** /memory — AGENTS.md & imports */
  memory?: () => string;
  /** /todos — current todo list */
  todos?: () => string;
  /** /cost — session token & cost totals */
  cost?: () => string;
  /** /resume — session picker data */
  resume?: () => string;
  /** /plan — toggle plan mode / status */
  plan?: () => string;
  /** /init — generate starter AGENTS.md */
  init?: () => Promise<string> | string;
  /** /doctor — environment checks */
  doctor?: () => Promise<string> | string;
  /** /revert [checkpointId] */
  revert?: (ckptId?: string) => Promise<string> | string;
}

export interface BuiltinCommand {
  /** command id without the leading slash ("help") */
  name: string;
  description: string;
  /** argument hint shown in the composer menu */
  usage?: string;
  run: (args: string, rt: CommandRuntime) => string | Promise<string>;
}

function unavailable(name: string): string {
  return "/" + name + " is not available in this session surface.";
}

export const BUILTIN_COMMANDS: BuiltinCommand[] = [
  {
    name: "help",
    description: "List available commands with argument hints",
    usage: "/help [command]",
    run: (args, rt) => {
      const entries = rt.catalog?.() ?? [];
      const wanted = args.trim().replace(/^\//, "");
      if (wanted !== "") {
        const hit = entries.find((e) => e.name === wanted);
        if (!hit) return "Unknown command \"/" + wanted + "\". Try /help to list commands.";
        return ["/" + hit.name + (hit.source !== "builtin" ? "  (" + hit.source + ")" : ""), hit.description].join("\n");
      }
      const groups = new Map<string, string[]>();
      for (const e of entries) {
        const hint = e.usage !== undefined && e.usage !== "" ? " — " + e.usage : " — " + e.description;
        const list = groups.get(e.source) ?? [];
        list.push("  /" + e.name + hint);
        groups.set(e.source, list);
      }
      if (groups.size === 0) return "No commands registered.";
      const lines: string[] = [];
      for (const [source, list] of groups) {
        lines.push(source + ":");
        lines.push(...list);
      }
      return lines.join("\n");
    },
  },
  {
    name: "clear",
    description: "Clear the in-memory conversation (persisted history is kept)",
    run: (_args, rt) => rt.clear?.() ?? unavailable("clear"),
  },
  {
    name: "compact",
    description: "Compact conversation history now, optionally focusing on instructions",
    usage: "/compact [focus instructions]",
    run: (args, rt) => Promise.resolve(rt.compact?.(args.trim() || undefined) ?? unavailable("compact")),
  },
  {
    name: "loop",
    description: "Repeat a prompt on an interval while this session stays open",
    usage: "/loop 5m <prompt> | /loop stop",
    run: (args, rt) => {
      if (rt.loop === undefined) return unavailable("loop");
      const text = args.trim();
      if (text === "") return rt.loop(undefined);
      if (text === "stop") return rt.loop(null);
      const parsed = parseLoopArgs(text);
      return "error" in parsed ? parsed.error : rt.loop(parsed);
    },
  },
  {
    name: "model",
    description: "Show or switch the active provider/model",
    usage: "/model [provider/model]",
    run: (args, rt) => Promise.resolve(rt.model?.(args.trim() || undefined) ?? unavailable("model")),
  },
  {
    name: "agents",
    description: "List available subagents (built-in + custom)",
    run: (_args, rt) => rt.agents?.() ?? unavailable("agents"),
  },
  {
    name: "permissions",
    description: "List current permission rules and mode",
    run: (_args, rt) => rt.permissions?.() ?? unavailable("permissions"),
  },
  {
    name: "mcp",
    description: "Show MCP server health with tool/resource/prompt lists",
    run: (_args, rt) => rt.mcp?.() ?? unavailable("mcp"),
  },
  {
    name: "memory",
    description: "Open/edit AGENTS.md and its imports",
    run: (_args, rt) => rt.memory?.() ?? unavailable("memory"),
  },
  {
    name: "todos",
    description: "Show the current todo list",
    run: (_args, rt) => rt.todos?.() ?? unavailable("todos"),
  },
  {
    name: "cost",
    description: "Show session token and cost totals",
    run: (_args, rt) => rt.cost?.() ?? unavailable("cost"),
  },
  {
    name: "resume",
    description: "Pick a previous session to resume (project scope)",
    run: (_args, rt) => rt.resume?.() ?? unavailable("resume"),
  },
  {
    name: "plan",
    description: "Toggle plan mode (research-only) and show its status",
    run: (_args, rt) => rt.plan?.() ?? unavailable("plan"),
  },
  {
    name: "init",
    description: "Generate a starter AGENTS.md for this workspace",
    run: (_args, rt) => Promise.resolve(rt.init?.() ?? unavailable("init")),
  },
  {
    name: "doctor",
    description: "Run environment checks (tooling, storage, providers)",
    run: (_args, rt) => Promise.resolve(rt.doctor?.() ?? unavailable("doctor")),
  },
  {
    name: "revert",
    description: "Revert workspace files to a checkpoint",
    usage: "/revert [checkpointId]",
    run: (args, rt) => Promise.resolve(rt.revert?.(args.trim() || undefined) ?? unavailable("revert")),
  },
];

export function builtinByName(name: string): BuiltinCommand | undefined {
  return BUILTIN_COMMANDS.find((b) => b.name === name);
}
