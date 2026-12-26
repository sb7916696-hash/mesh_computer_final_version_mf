/**
 * Subagent registry (spec 5): built-ins first, then `.harness\agents\*.md`
 * (user + project) and `.claude\agents\` read-compat. Built-ins always win on
 * name collision (predictability; collision logged as a warning). Custom file
 * format: YAML-ish frontmatter {name, description, tools, model, maxTurns} +
 * body = instructions prepended before the child's system prompt.
 */
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { BUILTIN_AGENTS, type AgentDef } from "./builtins.js";

export { type AgentDef } from "./builtins.js";

export interface AgentResolution {
  def: AgentDef;
  /** instruction body from the definition file (custom agents) */
  body: string;
  warnings: string[];
}

function listAgentFiles(...dirs: string[]): Array<{ file: string }> {
  const out: Array<{ file: string }> = [];
  for (const dir of dirs) {
    let entries: fs.Dirent[];
    try {
      entries = fs.readdirSync(dir, { withFileTypes: true });
    } catch {
      continue;
    }
    for (const e of entries) {
      if (e.isFile() && e.name.toLowerCase().endsWith(".md")) out.push({ file: path.join(dir, e.name) });
    }
  }
  return out;
}

function parseAgentFile(file: string): { def: AgentDef; body: string } | null {
  let raw: string;
  try {
    raw = fs.readFileSync(file, "utf-8");
  } catch {
    return null;
  }
  const m = /^---\r?\n([\s\S]*?)\r?\n---\r?\n?/.exec(raw);
  const head = m?.[1] ?? "";
  const body = m ? raw.slice((m[0] ?? "").length) : raw;
  const data: Record<string, string> = {};
  for (const line of head.split(/\r?\n/)) {
    const kv = /^([\w-]+):\s*(.*)$/.exec(line.trim());
    if (kv && kv[1] !== undefined && kv[2] !== undefined) {
      data[kv[1]] = kv[2].trim().replace(/^["']|["']$/g, "");
    }
  }
  const name = data.name ?? path.basename(file, path.extname(file));
  if (!/^[a-z0-9][a-z0-9-]*$/.test(name)) return null; // kebab/kebabish ids only
  const tools = data.tools !== undefined
    ? data.tools.split(",").map((t) => t.trim()).filter((t) => t.length > 0)
    : undefined;
  const maxTurns = data.maxTurns !== undefined && /^\d+$/.test(data.maxTurns) ? Math.max(1, Number(data.maxTurns)) : 25;
  return {
    def: {
      name,
      description: data.description ?? "",
      tools,
      model: data.model || undefined,
      maxTurns,
    },
    body: body.trim(),
  };
}

/**
 * Scans `%USERPROFILE%\.harness\agents`, `<workspace>\.harness\agents`, and
 * `<workspace>\.claude\agents`; built-ins win over custom on collision.
 */
export function loadAgents(
  workspaceRoot: string,
  userHome = os.homedir(),
  extraDirs: string[] = [],
): { defs: AgentDef[]; bodies: Map<string, string>; warnings: string[] } {
  const warnings: string[] = [];
  const standards: AgentDef[] = [...BUILTIN_AGENTS];
  const bodies = new Map<string, string>();
  const seen = new Set(standards.map((a) => a.name));
  for (const { file } of listAgentFiles(
    path.join(workspaceRoot, ".harness", "agents"),
    path.join(workspaceRoot, ".claude", "agents"),
    path.join(userHome, ".harness", "agents"),
    path.join(userHome, ".claude", "agents"),
    ...extraDirs,
  )) {
    const parsed = parseAgentFile(file);
    if (parsed === null) {
      warnings.push("ignored malformed agent definition: " + file);
      continue;
    }
    if (seen.has(parsed.def.name)) {
      warnings.push("custom agent \"" + parsed.def.name + "\" collides with a built-in; built-in wins");
      continue;
    }
    if (parsed.def.description.length === 0) {
      warnings.push("agent \"" + parsed.def.name + "\" has no description; excluded from Task registry");
      continue;
    }
    seen.add(parsed.def.name);
    standards.push(parsed.def);
    bodies.set(parsed.def.name, parsed.body);
  }
  return { defs: standards, bodies, warnings };
}

/** Resolves one agent id (exact). Unknown → null (caller makes the error result). */
export function resolveAgent(defs: AgentDef[], id: string): AgentDef | null {
  return defs.find((d) => d.name === id) ?? null;
}
