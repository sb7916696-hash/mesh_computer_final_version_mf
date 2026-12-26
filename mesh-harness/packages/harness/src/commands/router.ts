/**
 * Slash command router (spec 7): parse `/name args`, resolve built-in →
 * custom → MCP prompt, and expose the combined catalog for the UI menu.
 * Unknown commands produce a visible error and never start a turn.
 */
import type { BuiltinCommand, CommandRuntime } from "./builtins.js";
import { BUILTIN_COMMANDS, builtinByName } from "./builtins.js";
import { expandCustomCommand, loadCustomCommands, type CustomCommand, type CommandRootSpec, type ExpansionResult } from "./custom.js";

export interface McpPromptCommand {
  id: string; // `mcp__<server>__<promptName>`
  server: string;
  prompt: string;
  description?: string;
}

export interface CatalogEntry {
  name: string;
  description: string;
  source: "builtin" | "custom" | "mcp";
  usage?: string;
  allowedTools?: string[];
  model?: string;
}

export interface ParsedSlash {
  name: string;
  /** raw argument string after the command name */
  args: string;
}

/** Parses `/name args` (leading slash required). Non-slash input → null. */
export function parseSlash(input: string): ParsedSlash | null {
  const trimmed = input.trimStart();
  if (!trimmed.startsWith("/")) return null;
  const m = /^\/([A-Za-z0-9_.:-]+)[ \t]*([\s\S]*)$/.exec(trimmed);
  if (!m || m[1] === undefined) return null;
  return { name: m[1], args: (m[2] ?? "").trim() };
}

export type CommandOutcome =
  | { kind: "builtin"; name: string; output: string }
  | { kind: "prompt"; name: string; prompt: string; meta: { slashCommand: string; allowedTools?: string[]; model?: string } }
  | { kind: "mcp_prompt"; name: string; server: string; prompt: string; args: string }
  | { kind: "unknown"; name: string; message: string };

export interface CommandRouterOptions {
  roots?: CommandRootSpec[];
  /** MCP prompt commands (spec 8 bridges prompts/list into the catalog) */
  mcpPrompts?: McpPromptCommand[];
}

export class CommandRouter {
  readonly builtins: BuiltinCommand[];
  readonly customs: Map<string, CustomCommand> = new Map();
  readonly warnings: string[] = [];
  private mcpPrompts: McpPromptCommand[] = [];
  private skills: Array<{ id: string; name: string; description: string }> = [];

  constructor(opts: CommandRouterOptions = {}) {
    this.builtins = [...BUILTIN_COMMANDS];
    if (opts.roots !== undefined) {
      const loaded = loadCustomCommands(opts.roots);
      for (const [id, cmd] of loaded.commands) {
        if (builtinByName(id) !== undefined) {
          // built-in wins on collision (spec 7 edge case)
          this.warnings.push("custom command \"/" + id + "\" collides with a built-in; built-in wins");
          continue;
        }
        this.customs.set(id, cmd);
      }
      this.warnings.push(...loaded.warnings);
    }
    this.mcpPrompts = opts.mcpPrompts ?? [];
  }

  setMcpPrompts(prompts: McpPromptCommand[]): void {
    this.mcpPrompts = prompts;
  }

  /** Makes each skill invocable as `/<skill-name>`. */
  setSkills(skills: Iterable<{ id: string; name: string; description: string }>): void {
    this.skills = [...skills];
  }

  catalog(): CatalogEntry[] {
    const entries: CatalogEntry[] = this.builtins.map((b) => ({
      name: b.name,
      description: b.description,
      source: "builtin" as const,
      usage: b.usage,
    }));
    for (const c of this.customs.values()) {
      entries.push({
        name: c.id,
        description: c.description ?? "",
        source: "custom",
        allowedTools: c.allowedTools,
        model: c.model,
      });
    }
    for (const p of this.mcpPrompts) {
      entries.push({ name: p.id, description: p.description ?? "", source: "mcp" });
    }
    const taken = new Set(entries.map((e) => e.name));
    for (const skill of this.skills) {
      if (taken.has(skill.name) || !/^[A-Za-z0-9_.:-]+$/.test(skill.name)) continue;
      taken.add(skill.name);
      entries.push({ name: skill.name, description: skill.description, source: "custom" });
    }
    return entries;
  }

  /** Whether something would run this, without running it: a queued typo is refused when typed, not at the end of the run. */
  knows(input: string): boolean {
    const name = parseSlash(input)?.name;
    if (name === undefined) return false;
    return builtinByName(name) !== undefined
      || this.customs.has(name)
      || this.mcpPrompts.some((p) => p.id === name || p.id === "mcp__" + name)
      || this.skills.some((s) => s.name === name || s.id === name);
  }

  /** Resolves and executes a slash submission (spec 7 execution flow). */
  async execute(input: string, workspaceRoot: string, rt: CommandRuntime = {}): Promise<CommandOutcome> {
    const parsed = parseSlash(input);
    if (parsed === null) {
      return { kind: "unknown", name: "", message: "Not a slash command." };
    }
    const { name, args } = parsed;

    // 1. built-in wins (engine-side execution)
    const builtin = builtinByName(name);
    if (builtin !== undefined) {
      const output = await builtin.run(args, { ...rt, catalog: rt.catalog ?? (() => this.catalog()) });
      return { kind: "builtin", name, output };
    }

    // 2. custom markdown command → substituted prompt
    const custom = this.customs.get(name);
    if (custom !== undefined) {
      const expanded: ExpansionResult = expandCustomCommand(custom, args, workspaceRoot);
      if (!expanded.ok) {
        return { kind: "unknown", name, message: expanded.error ?? "Command expansion failed." };
      }
      return {
        kind: "prompt",
        name,
        prompt: expanded.text ?? "",
        meta: { slashCommand: name, allowedTools: custom.allowedTools, model: custom.model },
      };
    }

    // 3. MCP prompt command (spec 8)
    const mcp = this.mcpPrompts.find((p) => p.id === name || p.id === "mcp__" + name);
    if (mcp !== undefined) {
      return { kind: "mcp_prompt", name, server: mcp.server, prompt: mcp.prompt, args };
    }

    // 4. a skill, by name
    const skill = this.skills.find((s) => s.name === name || s.id === name);
    if (skill !== undefined) {
      return {
        kind: "prompt",
        name,
        prompt: "Load the skill \"" + skill.id + "\" with the Skill tool and follow it." + (args !== "" ? "\n\n" + args : ""),
        meta: { slashCommand: name },
      };
    }

    // 5. unknown → visible error, no turn
    const hint = this.catalog().slice(0, 8).map((e) => "/" + e.name).join(" ");
    return { kind: "unknown", name, message: "Unknown command \"/" + name + "\". Try:" + (hint !== "" ? " " + hint : "") };
  }
}
