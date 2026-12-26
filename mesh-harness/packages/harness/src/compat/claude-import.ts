/**
 * One-shot import of an existing Claude Code setup, from its documented config
 * files. Skills, commands and agents are read live from `~/.claude`, so only the
 * parts that need converting are handled here: MCP servers, hooks, permission
 * rules, global memory and installed plugins.
 *
 * Nothing runs during a scan, and only what the user selects is written. Sign-in
 * files such as `.credentials.json` are never opened. A literal credential in an
 * MCP config moves to the vault and is replaced by a `${secret:...}` reference.
 */
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { argHoldsSecret, normalizeExternalMcpServer, parseMcpServers, plaintextSecretFields } from "../mcp/config.js";
import { normalizeHookSettings, type HookConfig } from "../hooks/events.js";
import { installPluginFromDir, type PluginInfo } from "../plugins/plugins.js";

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function readJson(file: string): Record<string, unknown> {
  try {
    const parsed: unknown = JSON.parse(fs.readFileSync(file, "utf-8"));
    return isRecord(parsed) ? parsed : {};
  } catch {
    return {};
  }
}

function writeJson(file: string, doc: Record<string, unknown>): void {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, JSON.stringify(doc, null, 2) + "\n", "utf-8");
}

export interface ImportableMcpServer {
  name: string;
  scope: "user" | "project";
  type: string | null;
  /** names only; values are never returned from a scan */
  secretFields: string[];
  problem?: string;
}

export interface ClaudeImportPreview {
  found: boolean;
  /** read live from ~/.claude, needing no import */
  live: { skills: boolean; commands: boolean; agents: boolean };
  mcpServers: ImportableMcpServer[];
  hooks: Array<{ event: string; matcher: string | null; command: string }>;
  skippedHooks: string[];
  permissions: { allow: number; deny: number; ask: number };
  memory: boolean;
  plugins: Array<{ id: string; available: boolean }>;
}

export interface ClaudeImportSelection {
  mcpServers?: string[];
  hooks?: boolean;
  permissions?: boolean;
  memory?: boolean;
  plugins?: string[];
}

export interface ClaudeImportReport {
  mcpServers: string[];
  hooks: number;
  permissions: number;
  memory: boolean;
  plugins: PluginInfo[];
  secretsMoved: number;
  notes: string[];
}

interface Sources {
  home: string;
  claudeDir: string;
  settings: Record<string, unknown>;
  rawMcp: Array<{ name: string; scope: "user" | "project"; raw: unknown }>;
}

function loadSources(home: string, workspace: string): Sources {
  const claudeDir = path.join(home, ".claude");
  const settings = readJson(path.join(claudeDir, "settings.json"));
  const rawMcp: Sources["rawMcp"] = [];
  const userMcp = readJson(path.join(home, ".claude.json")).mcpServers;
  if (isRecord(userMcp)) {
    for (const [name, raw] of Object.entries(userMcp)) rawMcp.push({ name, scope: "user", raw });
  }
  const projectMcp = readJson(path.join(workspace, ".mcp.json")).mcpServers;
  if (isRecord(projectMcp)) {
    for (const [name, raw] of Object.entries(projectMcp)) {
      if (!rawMcp.some((s) => s.name === name)) rawMcp.push({ name, scope: "project", raw });
    }
  }
  return { home, claudeDir, settings, rawMcp };
}

function installedPlugins(claudeDir: string): Array<{ id: string; installPath: string | null }> {
  const doc = readJson(path.join(claudeDir, "plugins", "installed_plugins.json"));
  const plugins = isRecord(doc.plugins) ? doc.plugins : {};
  return Object.entries(plugins).map(([id, value]) => {
    const entry = Array.isArray(value) ? value[0] : value;
    const installPath = isRecord(entry) && typeof entry.installPath === "string" ? entry.installPath : null;
    return { id, installPath };
  });
}

function stringList(value: unknown): string[] {
  return Array.isArray(value) ? value.filter((v): v is string => typeof v === "string" && v !== "") : [];
}

export function scanClaudeConfig(home = os.homedir(), workspace = process.cwd()): ClaudeImportPreview {
  const sources = loadSources(home, workspace);
  const { claudeDir, settings } = sources;
  const hooks = normalizeHookSettings(settings.hooks);
  const permissions = isRecord(settings.permissions) ? settings.permissions : {};

  const mcpServers = sources.rawMcp.map(({ name, scope, raw }): ImportableMcpServer => {
    const normalized = normalizeExternalMcpServer(raw);
    if (normalized === null) {
      return { name, scope, type: null, secretFields: [], problem: "uses a transport this harness cannot run" };
    }
    const args = stringList(normalized.args);
    return {
      name,
      scope,
      type: typeof normalized.type === "string" ? normalized.type : null,
      secretFields: plaintextSecretFields(normalized).map((f) => f.field + "." + f.key),
      ...(args.some(argHoldsSecret) ? { problem: "has a credential in its command-line arguments" } : {}),
    };
  });

  return {
    found: fs.existsSync(claudeDir) || mcpServers.length > 0,
    live: {
      skills: fs.existsSync(path.join(claudeDir, "skills")),
      commands: fs.existsSync(path.join(claudeDir, "commands")),
      agents: fs.existsSync(path.join(claudeDir, "agents")),
    },
    mcpServers,
    hooks: hooks.hooks.map((h) => ({ event: h.event, matcher: h.matcher ?? null, command: h.command })),
    skippedHooks: hooks.skipped,
    permissions: {
      allow: stringList(permissions.allow).length,
      deny: stringList(permissions.deny).length,
      ask: stringList(permissions.ask).length,
    },
    memory: fs.existsSync(path.join(claudeDir, "CLAUDE.md")),
    plugins: installedPlugins(claudeDir).map(({ id, installPath }) => ({
      id,
      available: installPath !== null && fs.existsSync(installPath),
    })),
  };
}

/** `${VAR}` or `${VAR:-default}` as the whole value, else null. */
function envReference(value: string): { name: string; fallback?: string } | null {
  const m = /^\$\{([A-Za-z_][A-Za-z0-9_]*)(?::-([^}]*))?\}$/.exec(value.trim());
  if (m === null || m[1] === undefined) return null;
  return { name: m[1], ...(m[2] !== undefined ? { fallback: m[2] } : {}) };
}

function vaultKey(server: string, field: string, key: string): string {
  return ("mcp-" + server + "-" + field + "-" + key).replace(/[^A-Za-z0-9_-]/g, "_");
}

export async function applyClaudeImport(
  selection: ClaudeImportSelection,
  options: {
    home?: string;
    workspace?: string;
    storeSecret: (keyId: string, value: string) => Promise<void>;
  },
): Promise<ClaudeImportReport> {
  const home = options.home ?? os.homedir();
  const sources = loadSources(home, options.workspace ?? process.cwd());
  const settingsFile = path.join(home, ".harness", "settings.json");
  const doc = readJson(settingsFile);
  const report: ClaudeImportReport = {
    mcpServers: [],
    hooks: 0,
    permissions: 0,
    memory: false,
    plugins: [],
    secretsMoved: 0,
    notes: [],
  };

  // MCP servers
  const servers: Record<string, unknown> = isRecord(doc.mcpServers) ? { ...doc.mcpServers } : {};
  for (const name of selection.mcpServers ?? []) {
    const entry = sources.rawMcp.find((s) => s.name === name);
    const normalized = entry !== undefined ? normalizeExternalMcpServer(entry.raw) : null;
    if (normalized === null) {
      report.notes.push("MCP server \"" + name + "\" was not imported: unsupported configuration.");
      continue;
    }
    if (stringList(normalized.args).some(argHoldsSecret)) {
      report.notes.push("MCP server \"" + name + "\" was not imported: move the credential out of its arguments first.");
      continue;
    }
    const server: Record<string, unknown> = { ...normalized };
    let unresolved = false;
    for (const field of ["env", "headers"] as const) {
      if (!isRecord(server[field])) continue;
      const values: Record<string, unknown> = { ...server[field] };
      const secretKeys = new Set(
        plaintextSecretFields({ [field]: values }).filter((f) => f.field === field).map((f) => f.key),
      );
      for (const [key, value] of Object.entries(values)) {
        if (typeof value !== "string") continue;
        const ref = envReference(value);
        const resolved = ref !== null ? (process.env[ref.name] ?? ref.fallback) : value;
        if (ref !== null && resolved === undefined) {
          report.notes.push("MCP server \"" + name + "\": set " + ref.name + ", then import again (" + field + "." + key + ").");
          unresolved = true;
          continue;
        }
        if (secretKeys.has(key)) {
          const keyId = vaultKey(name, field, key);
          await options.storeSecret(keyId, resolved as string);
          values[key] = "${secret:" + keyId + "}";
          report.secretsMoved += 1;
        } else if (ref !== null) {
          values[key] = resolved;
        }
      }
      server[field] = values;
    }
    if (unresolved) continue;
    try {
      parseMcpServers({ [name]: server });
    } catch (e) {
      report.notes.push("MCP server \"" + name + "\" was not imported: " + (e as Error).message);
      continue;
    }
    servers[name] = server;
    report.mcpServers.push(name);
  }
  if (report.mcpServers.length > 0) doc.mcpServers = servers;

  // Hooks
  if (selection.hooks === true) {
    const incoming = normalizeHookSettings(sources.settings.hooks);
    const current: HookConfig[] = normalizeHookSettings(doc.hooks).hooks;
    const seen = new Set(current.map((h) => h.event + "\0" + (h.matcher ?? "") + "\0" + h.command));
    for (const hook of incoming.hooks) {
      const key = hook.event + "\0" + (hook.matcher ?? "") + "\0" + hook.command;
      if (seen.has(key)) continue;
      seen.add(key);
      current.push(hook);
      report.hooks += 1;
    }
    doc.hooks = current;
    for (const note of incoming.skipped) report.notes.push("Hook skipped: " + note + ".");
  }

  // Permission rules
  if (selection.permissions === true && isRecord(sources.settings.permissions)) {
    const from = sources.settings.permissions;
    const to = isRecord(doc.permissions) ? { ...doc.permissions } : {};
    for (const list of ["allow", "deny"] as const) {
      const merged = new Set(stringList(to[list]));
      for (const rule of stringList(from[list])) {
        if (!merged.has(rule)) report.permissions += 1;
        merged.add(rule);
      }
      if (merged.size > 0) to[list] = [...merged];
    }
    doc.permissions = to;
    const ask = stringList(from.ask).length;
    if (ask > 0) report.notes.push(ask + " \"ask\" rule(s) left out: unmatched tools already ask here.");
  }

  if (report.mcpServers.length > 0 || selection.hooks === true || selection.permissions === true) {
    writeJson(settingsFile, doc);
  }

  // Global memory: never overwrites an existing file
  if (selection.memory === true) {
    const from = path.join(sources.claudeDir, "CLAUDE.md");
    const to = path.join(home, ".harness", "AGENTS.md");
    if (fs.existsSync(to)) {
      report.notes.push("Memory not copied: " + to + " already exists.");
    } else if (fs.existsSync(from)) {
      fs.mkdirSync(path.dirname(to), { recursive: true });
      fs.copyFileSync(from, to);
      report.memory = true;
    }
  }

  // Plugins
  const available = installedPlugins(sources.claudeDir);
  for (const id of selection.plugins ?? []) {
    const entry = available.find((p) => p.id === id);
    if (entry?.installPath == null || !fs.existsSync(entry.installPath)) {
      report.notes.push("Plugin \"" + id + "\" was not imported: its files were not found.");
      continue;
    }
    try {
      report.plugins.push(installPluginFromDir(home, entry.installPath));
    } catch (e) {
      report.notes.push("Plugin \"" + id + "\" was not imported: " + (e as Error).message);
    }
  }
  return report;
}
