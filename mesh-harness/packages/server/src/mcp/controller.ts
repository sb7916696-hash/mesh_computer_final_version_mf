/**
 * MCP server lifecycle controller (spec 8 + 14): reads `mcpServers` from the
 * user/project settings files, keeps one McpManager per server process, and
 * exposes the merged config + live health view the UI needs. Servers added in
 * the app go to the user's `~/.harness/settings.json`; secrets stay as
 * `${ secret:KEY }` references and are resolved at connect time by the vault.
 */
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  McpManager,
  enabledPluginComponents,
  oauthKeyId,
  parseMcpServers,
  type BuiltinTool,
  type McpPromptCommand,
  type McpServerConfig,
  type OAuthStore,
  type WorkspaceTrustStore,
} from "@harness-studio/harness";
import type { McpListResponse, McpServerConfigBody } from "@harness-studio/shared";
import { badRequest, notFound } from "../errors.js";

export interface McpControllerOptions {
  workspaceRoot: string;
  /** Workspace trust: project servers start only in a folder the user approved. */
  trust: Pick<WorkspaceTrustStore, "isAllowed" | "editByUser">;
  getSecret: (keyId: string) => Promise<string | null>;
  /** Where tokens from signing in to a remote server are kept. */
  oauthStore?: OAuthStore;
  /** The address services send the user back to after signing in. */
  oauthRedirectUrl?: () => string;
  userHome?: string;
  /** Overridable for tests. */
  userSettingsPath?: string;
  projectSettingsPath?: string;
  log?: (level: "warn" | "error", message: string) => void;
}

type McpServerView = McpListResponse["servers"][number];

export class McpController {
  private readonly opts: McpControllerOptions;
  private readonly userSettingsPath: string;
  private projectSettingsPath: string;
  private workspaceRoot: string;
  private configs: Record<string, McpServerConfig> = {};
  private manager: McpManager | null = null;

  constructor(opts: McpControllerOptions) {
    this.opts = opts;
    this.workspaceRoot = opts.workspaceRoot;
    const home = opts.userHome ?? os.homedir();
    this.userSettingsPath = opts.userSettingsPath ?? path.join(home, ".harness", "settings.json");
    this.projectSettingsPath = opts.projectSettingsPath ?? path.join(opts.workspaceRoot, ".harness", "settings.json");
  }

  /** Switches the project settings file after a workspace change. */
  setWorkspaceRoot(dir: string): void {
    this.workspaceRoot = dir;
    this.projectSettingsPath = this.opts.projectSettingsPath ?? path.join(dir, ".harness", "settings.json");
    this.load();
  }

  /** Reads config and builds a manager; connecting is a separate step. */
  load(): void {
    const user = readSettings(this.userSettingsPath);
    const project = this.opts.trust.isAllowed(this.workspaceRoot) ? readSettings(this.projectSettingsPath) : {};
    const merged = {
      ...(isRecord(user.mcpServers) ? user.mcpServers : {}),
      ...(isRecord(project.mcpServers) ? project.mcpServers : {}),
    };
    try {
      this.configs = parseMcpServers(merged);
    } catch (e) {
      this.log("error", "invalid mcpServers config ignored: " + (e as Error).message);
      this.configs = {};
    }
    // Added after validation: a plugin's values are expanded in memory only, and
    // installing the plugin was the user's explicit decision to run them.
    this.configs = { ...enabledPluginComponents(this.opts.userHome ?? os.homedir()).mcpServers, ...this.configs };
    this.rebuild();
  }

  /** Builds a fresh manager over the current config (drops old connections). */
  rebuild(): void {
    if (this.manager !== null) {
      void this.manager.shutdown();
    }
    const { oauthStore, oauthRedirectUrl } = this.opts;
    this.manager = new McpManager(this.configs, {
      getSecret: this.opts.getSecret,
      log: this.log.bind(this),
      ...(oauthStore !== undefined && oauthRedirectUrl !== undefined
        ? { oauth: { store: oauthStore, redirectUrl: oauthRedirectUrl() } }
        : {}),
    });
  }

  /** Best-effort connect-all (startup, add, restart). */
  async connectAll(): Promise<void> {
    if (this.manager === null) return;
    await this.manager.connectAll();
  }

  list(): McpServerView[] {
    const health = new Map((this.manager?.health() ?? []).map((h) => [h.name, h]));
    return Object.entries(this.configs)
      .map(([name, config]): McpServerView => {
        const live = health.get(name);
        const status: McpServerView["status"] = config.disabled === true
          ? "disabled"
          : live?.status ?? "connecting";
        return {
          name,
          type: config.type,
          status,
          tools: (live?.tools ?? []).map((tool) => ({
            name: tool.bridgedName,
            description: tool.description,
            isReadOnly: tool.readOnlyHint,
          })),
          ...(live?.reason !== undefined && live.reason.length > 0 ? { error: live.reason } : {}),
          ...(live?.authUrl !== undefined ? { authUrl: live.authUrl } : {}),
        };
      })
      .sort((a, b) => a.name.localeCompare(b.name));
  }

  /**
   * Adds a server for this user, in every folder. Unlike a project's servers this
   * needs no folder trust: the user's own settings are never repository-controlled.
   */
  async addForUser(name: string, input: McpServerConfigBody): Promise<McpServerView> {
    let config: McpServerConfig | undefined;
    try {
      config = parseMcpServers({ [name]: input })[name];
    } catch (e) {
      throw badRequest((e as Error).message);
    }
    if (config === undefined) throw notFound(`Invalid MCP server config for ${name}`);
    writeSettings(this.userSettingsPath, (doc) => {
      const servers = isRecord(doc.mcpServers) ? doc.mcpServers : {};
      return { ...doc, mcpServers: { ...servers, [name]: config } };
    });
    this.load();
    await this.connectAll();
    return this.list().find((s) => s.name === name) ?? { name, type: config.type, status: "connecting", tools: [] };
  }

  /** Finishes a sign-in; returns the server's name, or null for an unknown attempt. */
  async finishSignIn(state: string, code: string): Promise<string | null> {
    return (await this.manager?.finishSignIn(state, code)) ?? null;
  }

  /** Forgets the tokens and asks for sign-in again. */
  async signOut(name: string): Promise<void> {
    if (!(name in this.configs)) throw notFound(`Unknown MCP server: ${name}`);
    await this.opts.oauthStore?.remove(oauthKeyId(name));
    this.rebuild();
    await this.connectAll();
  }

  async remove(name: string): Promise<boolean> {
    let removed = false;
    for (const file of [this.projectSettingsPath, this.userSettingsPath]) {
      const doc = readSettings(file);
      if (!isRecord(doc.mcpServers) || !(name in doc.mcpServers)) continue;
      this.opts.trust.editByUser(this.workspaceRoot, () => {
        writeSettings(file, (current) => {
          const servers = isRecord(current.mcpServers) ? { ...current.mcpServers } : {};
          delete servers[name];
          return { ...current, mcpServers: servers };
        });
      });
      removed = true;
    }
    if (!removed) return false;
    await this.opts.oauthStore?.remove(oauthKeyId(name));
    this.load();
    return true;
  }

  async restart(name: string): Promise<McpServerView> {
    if (!(name in this.configs)) throw notFound(`Unknown MCP server: ${name}`);
    this.rebuild();
    await this.connectAll();
    return this.list().find((s) => s.name === name) ?? { name, type: "stdio", status: "error", tools: [] };
  }

  /** Tools bridged into the agent loop (`mcp__server__tool`). */
  bridgedTools(): BuiltinTool[] {
    return this.manager?.bridgedTools() ?? [];
  }

  async expandPrompt(server: string, prompt: string, args: string): Promise<string> {
    if (this.manager === null) throw new Error("MCP is not running");
    return this.manager.expandPrompt(server, prompt, args);
  }

  promptCommands(): McpPromptCommand[] {
    return this.manager?.promptCommands() ?? [];
  }

  async shutdown(): Promise<void> {
    if (this.manager !== null) await this.manager.shutdown();
    this.manager = null;
  }

  private log(level: "warn" | "error", message: string): void {
    if (this.opts.log !== undefined) this.opts.log(level, message);
    else console.warn(`[mcp:${level}] ${message}`);
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function readSettings(file: string): Record<string, unknown> {
  try {
    if (!fs.existsSync(file)) return {};
    const parsed: unknown = JSON.parse(fs.readFileSync(file, "utf-8"));
    return isRecord(parsed) ? parsed : {};
  } catch {
    return {};
  }
}

function writeSettings(file: string, mutate: (doc: Record<string, unknown>) => Record<string, unknown>): void {
  const current = readSettings(file);
  const next = mutate(current);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, JSON.stringify(next, null, 2) + "\n", "utf-8");
}
