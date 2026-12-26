/**
 * `thevel mcp ...` and `thevel plugin ...`: the same changes as Settings in the
 * app, for the user's own configuration.
 */
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { parseMcpServers } from "./mcp/config.js";
import { ensureWorktree, listWorktrees, removeWorktree } from "./cli-runtime.js";
import { HookRunner, loadHookConfigs } from "./hooks/runner.js";
import { WorkspaceTrustStore } from "./permissions/workspace-trust.js";
import type { HookEventName } from "./hooks/events.js";
import {
  addMarketplace,
  installFromMarketplace,
  installPlugin,
  listMarketplacePlugins,
  listMarketplaces,
  listPlugins,
  removeMarketplace,
  removePlugin,
  setPluginEnabled,
  validatePlugin,
  type PluginInfo,
} from "./plugins/plugins.js";

function settingsFile(): string {
  return path.join(os.homedir(), ".harness", "settings.json");
}

function readSettings(): Record<string, unknown> {
  try {
    const parsed: unknown = JSON.parse(fs.readFileSync(settingsFile(), "utf-8"));
    return typeof parsed === "object" && parsed !== null ? (parsed as Record<string, unknown>) : {};
  } catch {
    return {};
  }
}

function writeSettings(doc: Record<string, unknown>): void {
  fs.mkdirSync(path.dirname(settingsFile()), { recursive: true });
  fs.writeFileSync(settingsFile(), JSON.stringify(doc, null, 2) + "\n", "utf-8");
}

export function runMcpCommand(argv: string[]): string {
  const [action, ...rest] = argv;
  const doc = readSettings();
  const servers = (doc.mcpServers ?? {}) as Record<string, unknown>;
  switch (action) {
    case "list": {
      const names = Object.keys(servers);
      return names.length === 0
        ? "No MCP servers in your settings."
        : names.map((n) => n + ": " + JSON.stringify(servers[n])).join("\n");
    }
    case "add": {
      const httpFlag = rest.indexOf("--http");
      if (httpFlag >= 0) rest.splice(httpFlag, 1);
      const [name, target, ...args] = rest;
      if (name === undefined || target === undefined) {
        throw new Error("Usage: thevel mcp add <name> <command> [args...]  |  thevel mcp add --http <name> <url>");
      }
      const server = httpFlag >= 0
        ? { type: "streamable-http", url: target }
        : { type: "stdio", command: target, ...(args.length > 0 ? { args } : {}) };
      parseMcpServers({ [name]: server });
      writeSettings({ ...doc, mcpServers: { ...servers, [name]: server } });
      return "Added MCP server " + name + ".";
    }
    case "remove": {
      const name = rest[0];
      if (name === undefined || !(name in servers)) throw new Error("Unknown MCP server: " + String(name));
      delete servers[name];
      writeSettings({ ...doc, mcpServers: servers });
      return "Removed MCP server " + name + ".";
    }
    default:
      throw new Error("Usage: thevel mcp list | add | remove");
  }
}

function describe(p: PluginInfo): string {
  return p.name + (p.version !== null ? " " + p.version : "") + (p.enabled ? "" : " (disabled)") +
    " — " + p.skills + " skills, " + p.commands + " commands, " + p.agents + " agents, " + p.hooks + " hooks, " + p.mcpServers.length + " MCP";
}

export function runPluginCommand(argv: string[]): string {
  const home = os.homedir();
  const [action, ...rest] = argv;
  const name = rest[0];
  const required = (): string => {
    if (name === undefined) throw new Error("Usage: thevel plugin " + String(action) + " <name>");
    return name;
  };
  switch (action) {
    case "validate": {
      const { errors, warnings } = validatePlugin(required());
      const lines = [...errors.map((e) => "error    " + e), ...warnings.map((w) => "warning  " + w)];
      if (errors.length > 0) process.exitCode = 1;
      return lines.length > 0 ? lines.join("\n") : "Looks good.";
    }
    case "list": {
      const plugins = listPlugins(home);
      return plugins.length === 0 ? "No plugins installed." : plugins.map(describe).join("\n");
    }
    case "install": {
      const target = required();
      // A folder or https URL installs directly; anything else is a marketplace id.
      const direct = /^https:\/\//i.test(target) || fs.existsSync(target);
      const info = direct ? installPlugin(home, target) : installFromMarketplace(home, target);
      return "Installed " + describe(info);
    }
    case "remove":
    case "uninstall":
      if (!removePlugin(home, required())) throw new Error("Unknown plugin: " + String(name));
      return "Removed " + String(name) + ".";
    case "enable":
    case "disable":
      setPluginEnabled(home, required(), action === "enable");
      return (action === "enable" ? "Enabled " : "Disabled ") + String(name) + ".";
    case "browse": {
      const needle = (name ?? "").toLowerCase();
      const hits = listMarketplacePlugins(home).filter((p) => (p.name + " " + p.description).toLowerCase().includes(needle));
      return hits.length === 0 ? "Nothing found." : hits.map((p) => p.id + (p.description !== "" ? " — " + p.description : "")).join("\n");
    }
    case "marketplace": {
      const [sub, arg] = rest;
      if (sub === "list") {
        const markets = listMarketplaces(home);
        return markets.length === 0 ? "No marketplaces." : markets.map((m) => m.name + " (" + m.origin + ")").join("\n");
      }
      if (sub === "add" && arg !== undefined) return "Added marketplace " + addMarketplace(home, arg).name + ".";
      if (sub === "remove" && arg !== undefined) {
        if (!removeMarketplace(home, arg)) throw new Error("Unknown marketplace: " + arg);
        return "Removed marketplace " + arg + ".";
      }
      throw new Error("Usage: thevel plugin marketplace list | add <source> | remove <name>");
    }
    default:
      throw new Error("Usage: thevel plugin list | browse | install | remove | enable | disable | marketplace");
  }
}

/**
 * `thevel worktree list|create|remove`: worktree bookkeeping outside a session.
 * WorktreeCreate/WorktreeRemove fire from the user's own hooks, like every
 * other lifecycle event.
 */
export async function runWorktreeCommand(argv: string[], cwd: string): Promise<string> {
  const [action, name, ...rest] = argv;
  const repo = path.resolve(cwd);
  switch (action) {
    case "list": {
      const names = listWorktrees(repo);
      return names.length === 0
        ? "No worktrees in " + repo + "."
        : names.map((n) => n + "  " + path.join(repo, ".worktrees", n)).join("\n");
    }
    case "create": {
      if (name === undefined || name === "") throw new Error("Usage: thevel worktree create <name>");
      const target = ensureWorktree(repo, name);
      await fireWorktreeHook(repo, "WorktreeCreate", name, target);
      return "Worktree at " + target + " on branch thevel/" + name + ".";
    }
    case "remove":
    case "rm": {
      if (name === undefined || name === "") throw new Error("Usage: thevel worktree remove <name> [--force]");
      const target = removeWorktree(repo, name, rest.includes("--force"));
      await fireWorktreeHook(repo, "WorktreeRemove", name, target);
      return "Removed " + target + ".";
    }
    default:
      throw new Error("Usage: thevel worktree list | create <name> | remove <name> [--force]");
  }
}

async function fireWorktreeHook(repo: string, event: HookEventName, worktree: string, target: string): Promise<void> {
  const home = os.homedir();
  const trusted = new WorkspaceTrustStore(home).isAllowed(repo);
  const runner = new HookRunner({
    configs: loadHookConfigs([
      { base: home, file: path.join(".harness", "settings.json"), source: "user" },
      ...(trusted
        ? [{ base: repo, file: path.join(".harness", "settings.json"), source: "project" as const }]
        : []),
    ]),
    sessionId: "cli-worktree",
    cwd: repo,
  });
  try {
    await runner.fire(event, { worktree, reason: target });
  } catch { /* a broken hook never blocks the worktree command */ }
}
