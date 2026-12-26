/**
 * Server composition root (spec 14): wires the vault, SQLite store, provider
 * registry, SSE hub, MCP controller, settings and the per-session runtime
 * manager into one injectable `ServerContext`.
 *
 * Everything is injectable so the contract/SSE/fault suites can run without a
 * real OS keyring, a real workspace, or a live provider.
 */
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import type { FastifyInstance } from "fastify";
import { SessionStore, WorkspaceTrustStore, resolveRequestedMode, type PermissionMode } from "@harness-studio/harness";
import {
  createDefaultRegistry,
  loadStaticCatalog,
  type ModelInfo,
  type ProviderRegistry,
} from "@harness-studio/providers";
import { BrowserController, createBrowserTool } from "./browser/controller.js";
import { TerminalController } from "./terminal/controller.js";
import { SseHub } from "./hub/hub.js";
import { McpController } from "./mcp/controller.js";
import { RuntimeManager, type CustomProviderProfile } from "./session/manager.js";
import { Scheduler } from "./schedules.js";
import { SettingsController, customProfilesFromSettings } from "./settings.js";
import { ModelPool } from "./model-pool.js";
import { MCP_APPS } from "./agents.js";
import { Connections, ModelRouter, Router, RouterSettings } from "./router/index.js";
import { BridgeHub } from "./bridge.js";
import { Vault, defaultDataDir } from "./vault/vault.js";
import { createLogger } from "./logging.js";
import { WorkspaceController } from "./workspace.js";

export interface ServerConfig {
  workspaceRoot: string;
  host: string;
  port: number;
  authToken?: string;
  version: string;
  startedAt: number;
}

export interface ServerContext {
  app: FastifyInstance;
  config: ServerConfig;
  vault: Vault;
  store: SessionStore;
  registry: ProviderRegistry;
  hub: SseHub;
  mcp: McpController;
  sessions: RuntimeManager;
  routerSettings: RouterSettings;
  modelPool: ModelPool;
  router: Router;
  modelRouter: ModelRouter;
  /** How THE-VEL reaches each CLI agent as a model, worked out by itself (router/connect.ts). */
  connections: Connections;
  bridge: BridgeHub;
  workspace: WorkspaceController;
  settings: SettingsController;
  trust: WorkspaceTrustStore;
  terminals: TerminalController;
  browser: BrowserController;
  scheduler: Scheduler;
  /** Static provider catalog (injectable in tests). */
  catalog: ModelInfo[];
  dataDir: string;
  userHome: string;
  log: (level: "warn" | "error", message: string) => void;
}

export interface ContextOptions {
  workspaceRoot: string;
  host: string;
  port: number;
  authToken?: string;
  version: string;
  vault?: Vault;
  store?: SessionStore;
  registry?: ProviderRegistry;
  catalog?: ModelInfo[];
  dataDir?: string;
  dbPath?: string;
  userHome?: string;
  heartbeatMs?: number;
  ripgrep?: boolean;
  extraRoots?: string[];
  log?: (level: "warn" | "error", message: string) => void;
  /** Opt-in redacted log file (spec 15 §S3). Omitted = stderr only. */
  logFile?: string;
}

/**
 * Custom profiles from user settings, plus the project's in a trusted folder
 * (spec 13). A user's own gateways stay available in every workspace.
 */
export function loadCustomProfiles(settings: SettingsController): Record<string, CustomProviderProfile> {
  return customProfilesFromSettings(settings.effective());
}

/** Re-applies everything that depends on the workspace's settings and its trust state. */
export function reloadWorkspaceConfig(ctx: Omit<ServerContext, "app">): void {
  ctx.mcp.load();
  ctx.sessions.setCustomProviders(loadCustomProfiles(ctx.settings));
  ctx.sessions.setDefaultMode(workspaceDefaultMode(ctx.settings, ctx.log));
  ctx.sessions.applyWorkspaceTrust();
  void ctx.mcp.connectAll().catch((e: unknown) => {
    ctx.log("warn", "MCP connect failed: " + (e as Error).message);
  });
}

const PERMISSION_MODES = ["default", "auto", "acceptEdits", "plan", "bypass"] as const;

function asPermissionMode(value: unknown): PermissionMode | undefined {
  return typeof value === "string" && (PERMISSION_MODES as readonly string[]).includes(value)
    ? (value as PermissionMode)
    : undefined;
}

/**
 * Spec 15 §S9: a project's .harness/settings.json is repository-controlled, so it
 * may never choose bypass, and it chooses nothing at all until the folder is trusted.
 */
function workspaceDefaultMode(
  settings: SettingsController,
  log: (level: "warn" | "error", message: string) => void,
): PermissionMode {
  const decision = resolveRequestedMode(asPermissionMode(settings.effectiveProject().permissionMode), "project-settings");
  if (decision.downgraded) {
    log("warn", "project settings requested bypass: " + (decision.reason ?? "downgraded to default"));
  }
  return decision.mode;
}

export function createContext(opts: ContextOptions): Omit<ServerContext, "app"> {
  const workspaceRoot = path.resolve(opts.workspaceRoot);
  if (!fs.existsSync(workspaceRoot) || !fs.statSync(workspaceRoot).isDirectory()) {
    throw new Error(`Workspace is not a directory: ${workspaceRoot}`);
  }
  const userHome = opts.userHome ?? os.homedir();
  const dataDir = opts.dataDir ?? defaultDataDir();
  const log = opts.log ?? createLogger(opts.logFile !== undefined ? { logFile: opts.logFile } : {});

  const vault = opts.vault ?? new Vault({ dataDir });
  vault.ensureDataDir();

  const store = opts.store ?? new SessionStore(opts.dbPath ?? path.join(dataDir, "harness.db"));
  const registry = opts.registry ?? createDefaultRegistry();
  const catalog = opts.catalog ?? loadStaticCatalog();
  const hub = new SseHub({ store, heartbeatMs: opts.heartbeatMs, log });

  const trust = new WorkspaceTrustStore(userHome);
  const settings = new SettingsController({
    workspaceRoot,
    userHome,
    isProjectTrusted: (root) => trust.isAllowed(root),
  });
  const mcp = new McpController({
    workspaceRoot,
    userHome,
    trust,
    getSecret: (keyId) => vault.read(keyId),
    oauthStore: {
      read: (keyId) => vault.read(keyId),
      write: async (keyId, value) => {
        await vault.write(keyId, value);
      },
      remove: async (keyId) => {
        await vault.delete(keyId);
      },
    },
    oauthRedirectUrl: () => "http://127.0.0.1:" + opts.port + "/api/mcp/oauth/callback",
    log,
  });
  mcp.load();

  const browser = new BrowserController();

  const routerSettings = new RouterSettings(settings, {
    benchmarks: path.join(userHome, ".harness", "model-benchmarks.json"),
    schema: path.join(userHome, ".harness", "model-benchmarks.schema.json"),
    stats: path.join(dataDir, "router-profiles.json"),
  });
  // The router, set below; the pool tells it when an agent's daily window is used up.
  let routerRef: Router | null = null;
  const modelPool = new ModelPool(path.join(userHome, ".harness", "model-pool.json"), {
    setAside: (agentId, reason, until) => {
      const rest = Math.max(60_000, (until ?? Date.now() + 60 * 60_000) - Date.now());
      for (const m of modelPool.view().models) if (m.agentId === agentId) routerRef?.rest(m.key, rest, reason);
      routerRef?.rest(agentId + "/worker", rest, reason);
    },
  });
  // query → router → a model on this device. Benchmark priors come from the user's file.
  const router = new Router(modelPool, {
    prior: (_agentId, modelId, level) => routerSettings.prior(modelId, level === "easy" ? "speed" : level === "hard" ? "reasoning" : "coding"),
  });
  routerRef = router;
  // query → router → a model; THE-VEL runs every tool. Its direct models come from the
  // provider list, set when the provider routes are registered.
  const modelRouter = new ModelRouter(router);
  // Tests start with none found: nothing is run against the agents on the machine.
  const connections = new Connections(process.env.VITEST !== undefined ? null : path.join(userHome, ".harness", "cli-connections.json"), {
    // Each agent is proved with its cheapest free model (OpenCode: its own Zen models only).
    probeModel: (agentId) => {
      const models = modelPool.usableModels(agentId, 60).filter((m) => m.access === "free" || m.access === "login");
      const pick = (agentId === "opencode" ? models.filter((m) => m.access === "free") : models)
        .sort((a, b) => Number(b.tier === "fast") - Number(a.tier === "fast") || Number(/low|lite|mini|nano|flash/i.test(b.modelId)) - Number(/low|lite|mini|nano|flash/i.test(a.modelId)))[0];
      return pick === undefined || pick.modelId === "default" ? null : pick.modelId;
    },
    // OpenCode's free Zen models, for its server way: each has its own allowance.
    // Free models to try in turn when one's allowance is used up (OpenCode limits each on its own).
    probeModels: (agentId) => modelPool.usableModels(agentId, 60).filter((m) => m.access === "free").map((m) => m.modelId),
    // A proved way is that model's test too: the pool never spends a second prompt on it.
    onProved: (agentId, modelId, ms) => modelPool.recordProof(agentId, modelId, { ok: true, ms }),
  });
  modelRouter.setConnections(connections);
  // "Require harness-owned writes": a CLI edits files itself only with the user's per-agent say-so.
  modelRouter.setPolicy({ mayActDirectly: (agentId) => routerSettings.mayActDirectly(agentId) });
  const bridge = new BridgeHub();
  router.setWorkers({
    list: () => MCP_APPS.filter((m) => m.present !== undefined).flatMap((m) => {
      const seen = bridge.lastSeen.get(m.id);
      return seen === undefined ? [] : [{ id: m.id, name: m.name, lastSeen: seen }];
    }),
    run: (id, task, signal) => bridge.run(id, "task", task, "", signal),
  });
  const sessions = new RuntimeManager({
    modelPool,
    router,
    modelRouter,
    routerSettings,
    bridge,
    extraTools: [createBrowserTool(browser)],
    store,
    vault,
    registry,
    hub,
    mcp,
    workspaceRoot,
    userHome,
    dataRoot: dataDir,
    catalog,
    trust,
    customProviders: loadCustomProfiles(settings),
    defaultMode: workspaceDefaultMode(settings, log),
    ...(opts.extraRoots !== undefined ? { extraRoots: opts.extraRoots } : {}),
    log,
  });

  const workspace = new WorkspaceController({
    cwd: workspaceRoot,
    ...(opts.ripgrep !== undefined ? { ripgrep: opts.ripgrep } : {}),
  });

  const terminals = new TerminalController({
    cwd: () => workspace.path,
    env: () => vault.sanitizeEnv(),
    log,
  });

  return {
    config: {
      workspaceRoot,
      host: opts.host,
      port: opts.port,
      ...(opts.authToken !== undefined ? { authToken: opts.authToken } : {}),
      version: opts.version,
      startedAt: Date.now(),
    },
    vault,
    store,
    registry,
    hub,
    mcp,
    sessions,
    routerSettings,
    modelPool,
    router,
    modelRouter,
    connections,
    bridge,
    workspace,
    settings,
    trust,
    terminals,
    browser,
    scheduler: new Scheduler(userHome, sessions, log),
    catalog,
    dataDir,
    userHome,
    log,
  };
}
