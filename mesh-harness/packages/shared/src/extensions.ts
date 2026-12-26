/**
 * Contracts for the extension routes (skills, plugins, hooks, Claude Code
 * import) and the terminal and browser panels.
 */
import { z } from "zod";

export const PluginViewSchema = z.object({
  name: z.string(),
  version: z.string().nullable(),
  description: z.string(),
  enabled: z.boolean(),
  skills: z.number(),
  commands: z.number(),
  agents: z.number(),
  hooks: z.number(),
  mcpServers: z.array(z.string()),
  warnings: z.array(z.string()),
  options: z.array(z.object({
    key: z.string(),
    title: z.string(),
    description: z.string(),
    sensitive: z.boolean(),
    required: z.boolean(),
    set: z.boolean(),
  })),
});

export const PluginOptionsBodySchema = z.object({ values: z.record(z.string(), z.string()) });

export const HookViewSchema = z.object({
  /** position in the user settings list; null for rows that cannot be removed here */
  index: z.number().nullable(),
  scope: z.enum(["user", "project", "plugin"]),
  event: z.string(),
  matcher: z.string().nullable(),
  command: z.string(),
  timeout: z.number(),
});

export const ExtensionsResponseSchema = z.object({
  skills: z.array(z.object({
    id: z.string(),
    name: z.string(),
    description: z.string(),
    source: z.string(),
    removable: z.boolean(),
  })),
  plugins: z.array(PluginViewSchema),
  hooks: z.array(HookViewSchema),
  hookEvents: z.array(z.string()),
  commands: z.array(z.object({ name: z.string(), description: z.string() })),
  agents: z.array(z.object({ name: z.string(), description: z.string() })),
});

export const SkillCreateBodySchema = z.union([
  z.object({ fromPath: z.string().min(1) }),
  /** A git repository holding one skill, or several under `skills/`. */
  z.object({ fromUrl: z.string().url() }),
  z.object({
    name: z.string().regex(/^[a-z0-9][a-z0-9-]*$/, "Use lowercase letters, digits and hyphens"),
    description: z.string().min(1).max(1024),
    body: z.string().min(1),
  }),
]);

export const PluginInstallBodySchema = z.object({ source: z.string().min(1) });
export const PluginPatchBodySchema = z.object({ enabled: z.boolean() });

export const MarketplacesResponseSchema = z.object({
  marketplaces: z.array(z.object({ name: z.string(), origin: z.enum(["thevel", "claude"]) })),
  plugins: z.array(z.object({
    id: z.string(),
    name: z.string(),
    marketplace: z.string(),
    description: z.string(),
    version: z.string().nullable(),
  })),
});

export const HookCreateBodySchema = z.object({
  event: z.string().min(1),
  matcher: z.string().optional(),
  /** What runs: a shell command, an address to POST to, or a question for the model. */
  type: z.enum(["command", "http", "prompt", "agent"]).optional(),
  command: z.string().min(1),
  timeout: z.number().positive().max(600).optional(),
});

export const OutputStylesResponseSchema = z.object({
  styles: z.array(z.object({ id: z.string(), name: z.string(), description: z.string() })),
  selected: z.string(),
});

export const MemoryResponseSchema = z.object({
  enabled: z.boolean(),
  notes: z.array(z.string()),
  file: z.string(),
});

export const StatusLineResponseSchema = z.object({ text: z.string().nullable() });

export const ScheduleViewSchema = z.object({
  id: z.string(),
  name: z.string(),
  prompt: z.string(),
  schedule: z.string(),
  workspace: z.string(),
  providerId: z.string().nullable(),
  modelId: z.string().nullable(),
  mode: z.enum(["default", "acceptEdits", "plan"]),
  enabled: z.boolean(),
  nextRunAt: z.number(),
  lastRunAt: z.number().nullable(),
  lastSessionId: z.string().nullable(),
});
export const SchedulesResponseSchema = z.object({ tasks: z.array(ScheduleViewSchema) });
export const ScheduleCreateBodySchema = z.object({
  name: z.string().min(1).max(100),
  prompt: z.string().min(1),
  schedule: z.string().min(1),
  providerId: z.string().nullable().optional(),
  modelId: z.string().nullable().optional(),
  mode: z.enum(["default", "acceptEdits", "plan"]).optional(),
});
export const SchedulePatchBodySchema = z.object({ enabled: z.boolean() });

export const WorkspaceRecentResponseSchema = z.object({ recent: z.array(z.string()) });
export const RouterViewSchema = z.object({
  thinking: z.enum(["default", "low", "medium", "high"]),
  /** File changes go through THE-VEL's own checkpointed tools (default on). */
  harnessOwnedWrites: z.boolean().default(true),
  /** Agents the user has let edit files themselves (snapshot before, diff after). */
  directAccess: z.record(z.string(), z.boolean()).default({}),
  scan: z.object({
    running: z.boolean(),
    step: z.string(),
    done: z.number(),
    total: z.number(),
    finishedAt: z.number().nullable(),
    apps: z.array(z.object({
      id: z.string(),
      name: z.string(),
      kind: z.enum(["cli", "gui", "both", "runtime"]),
      path: z.string().nullable(),
      running: z.boolean(),
      sources: z.array(z.string()),
      bridge: z.boolean(),
      testing: z.boolean(),
      evidence: z.array(z.object({ source: z.string(), detail: z.string() })),
      transport: z.string().nullable(),
      status: z.enum(["connected", "ready", "needs attention", "not connectable", "candidate"]),
      reasonCode: z.string(),
      humanReason: z.string(),
      fixHint: z.string(),
      ways: z.array(z.object({ way: z.string(), result: z.enum(["ok", "failed", "not tried", "not available"]), detail: z.string() })),
      cli: z.object({ id: z.string(), path: z.string(), offPath: z.boolean() }).optional(),
      handshake: z.object({ ok: z.boolean(), at: z.number(), ms: z.number(), pid: z.number().nullable(), model: z.string().nullable(), excerpt: z.string(), error: z.string().optional() }).optional(),
    })),
    registrySize: z.number(),
    agents: z.array(z.object({ id: z.string(), name: z.string(), path: z.string(), ready: z.boolean(), acp: z.boolean(), problem: z.string().optional(), offPath: z.boolean().optional(), inRouter: z.boolean() })),
    mcpApps: z.array(z.object({ id: z.string(), name: z.string(), file: z.string(), present: z.boolean(), connected: z.boolean() })),
    added: z.array(z.string()),
  }),
});
const PoolProbeSchema = z.object({ ok: z.boolean(), at: z.number(), ms: z.number(), inputTokens: z.number().nullable(), outputTokens: z.number().nullable(), error: z.string().optional(), agentVersion: z.string() });
export const ModelPoolViewSchema = z.object({
  budget: z.object({ probesPerAgentPerDay: z.number(), autoVerify: z.boolean() }),
  agents: z.array(z.object({
    agentId: z.string(),
    name: z.string(),
    version: z.string(),
    listedAt: z.number().nullable(),
    listError: z.string().nullable(),
    listing: z.enum(["listed", "configured only"]),
    paid: z.enum(["none listed", "listed, not tested", "working", "not working"]),
    allowPaid: z.boolean(),
    spent: z.object({ day: z.string(), probes: z.number(), tokens: z.number() }),
    window: z.object({ minutes: z.number(), startedAt: z.number().nullable(), day: z.string(), usedUp: z.boolean() }).optional(),
    minutesLeft: z.number().nullable(),
  })),
  models: z.array(z.object({
    key: z.string(),
    agentId: z.string(),
    modelId: z.string(),
    label: z.string(),
    access: z.enum(["free", "login", "paid", "unknown"]),
    tier: z.enum(["fast", "balanced", "strong"]),
    quotaGroup: z.string(),
    contextWindow: z.number().nullable(),
    tools: z.boolean().nullable(),
    reasoning: z.boolean().nullable(),
    released: z.string().nullable(),
    firstSeen: z.number(),
    lastSeen: z.number(),
    gone: z.boolean(),
    state: z.enum(["new", "priors only", "processing", "tested", "failed", "excluded", "paid (not tested)"]),
    reason: z.string(),
    probe: PoolProbeSchema.optional(),
  })),
  changes: z.array(z.object({ at: z.number(), agentId: z.string(), text: z.string() })),
  running: z.array(z.string()),
});
export type ModelPoolView = z.infer<typeof ModelPoolViewSchema>;
export const CliRouterViewSchema = z.object({
  lastKey: z.string().nullable(),
  /** What startup is still doing before every agent is ready, or null. */
  preparing: z.string().nullable(),
  cooldowns: z.array(z.object({ key: z.string(), until: z.number(), reason: z.string(), state: z.enum(["BUSY", "RATE_LIMITED", "QUOTA_EXHAUSTED", "BILLING_REQUIRED", "AUTH", "CAPABILITY_MISMATCH"]).optional() })),
  decisions: z.array(z.object({
    at: z.number(),
    prompt: z.string(),
    rating: z.object({ level: z.enum(["easy", "medium", "hard"]), confidence: z.number(), why: z.array(z.string()) }),
    picked: z.string().nullable(),
    tried: z.array(z.object({ key: z.string(), transport: z.enum(["acp", "headless", "worker", "direct", "cli-text", "agent"]).nullable(), result: z.enum(["answered", "limit", "busy", "failed"]), detail: z.string(), ms: z.number() })),
  })),
  /** What each level would pick right now, best first. */
  preview: z.record(z.enum(["easy", "medium", "hard"]), z.array(z.object({ key: z.string(), label: z.string(), score: z.number(), why: z.string() }))),
  /** How THE-VEL reaches each CLI agent as a model, found by itself from the agent's help. */
  connections: z.array(z.object({
    agentId: z.string(),
    name: z.string(),
    agentVersion: z.string(),
    state: z.enum(["connected", "testing", "quota exhausted", "rate limited", "busy", "not signed in", "uses an API key", "no way found", "interactive only"]),
    /** How it is reached: CLI-ACP, LOCAL-HTTP, CLI-HEADLESS, MCP-WORKER, API-KEY or INTERACTIVE-ONLY. */
    transport: z.string().nullable(),
    way: z.string().nullable(),
    /** The protocol works. */
    handshakeOk: z.boolean(),
    /** A real model answered a real task in this session. */
    hasUsableQuota: z.boolean(),
    /** The model that really answered, as the agent reported it. */
    answeredModel: z.string().nullable(),
    unavailable: z.object({ state: z.enum(["BUSY", "RATE_LIMITED", "QUOTA_EXHAUSTED", "BILLING_REQUIRED", "AUTH", "CAPABILITY_MISMATCH"]), until: z.number(), reason: z.string(), scope: z.enum(["model", "account", "unknown"]).optional(), basis: z.enum(["provider", "assumed"]).optional() }).optional(),
    note: z.string(),
    tried: z.array(z.object({ way: z.string(), transport: z.string(), command: z.string().optional(), ok: z.boolean(), ms: z.number(), error: z.string().optional(), answeredModel: z.string().nullable().optional() })),
    at: z.number(),
    finder: z.number().optional(),
  })),
});
export type CliRouterView = z.infer<typeof CliRouterViewSchema>;
export const RouterPutBodySchema = z.object({
  thinking: z.enum(["default", "low", "medium", "high"]).optional(),
  harnessOwnedWrites: z.boolean().optional(),
  directAccess: z.object({ agentId: z.string().min(1).max(80), allowed: z.boolean() }).optional(),
});
export const GlobalHomeResponseSchema = z.object({
  home: z.string(),
  settings: z.string(),
  skills: z.string(),
  agents: z.string(),
  commands: z.string(),
  plugins: z.string(),
  outputStyles: z.string(),
  projects: z.string(),
  data: z.string(),
});
export const WorkspaceBrowseResponseSchema = z.object({
  path: z.string(),
  parent: z.string().nullable(),
  dirs: z.array(z.string()),
});
export const BackgroundProcessesResponseSchema = z.object({
  processes: z.array(z.object({
    id: z.string(),
    command: z.string(),
    pid: z.number(),
    running: z.boolean(),
    exitCode: z.number().nullable(),
    tail: z.string(),
  })),
});

export const ProviderDirectoryResponseSchema = z.object({
  providers: z.array(z.object({
    id: z.string(),
    name: z.string(),
    baseUrl: z.string(),
    category: z.string(),
    keyUrl: z.string().optional(),
    local: z.boolean().optional(),
    /** Parts of the address the user fills in, such as RESOURCE. */
    placeholders: z.array(z.string()),
    added: z.boolean(),
  })),
});

export const ProviderAddBodySchema = z.object({
  id: z.string().regex(/^[a-z0-9][a-z0-9._-]{0,62}$/, "Use lowercase letters, digits, dots, hyphens and underscores"),
  displayName: z.string().min(1).max(100),
  baseUrl: z.string().url(),
  /** For a service with no model list: the model ids to offer. */
  modelIds: z.array(z.string().min(1)).max(100).optional(),
});

export const ConnectorsResponseSchema = z.object({
  connectors: z.array(z.object({
    id: z.string(),
    name: z.string(),
    url: z.string(),
    transport: z.string(),
    category: z.string(),
    description: z.string(),
    added: z.boolean(),
    /** Live state once it is added, so the row can say "sign in" instead of "added". */
    status: z.enum(["connected", "connecting", "needs_auth", "error"]).optional(),
    authUrl: z.string().optional(),
    error: z.string().optional(),
  })),
});

export const ConnectorAddBodySchema = z.object({
  /** Name it is listed under; lowercase, as tool names are built from it. */
  name: z.string().regex(/^[a-z0-9][a-z0-9-]{0,62}$/, "Use lowercase letters, digits and hyphens"),
  url: z.string().url(),
  transport: z.enum(["streamable-http", "sse"]).optional(),
  /** Used instead of signing in. Goes to the vault, never into a settings file. */
  token: z.string().min(1).optional(),
});

export const ClaudeImportPreviewSchema = z.object({
  found: z.boolean(),
  live: z.object({ skills: z.boolean(), commands: z.boolean(), agents: z.boolean() }),
  mcpServers: z.array(z.object({
    name: z.string(),
    scope: z.enum(["user", "project"]),
    type: z.string().nullable(),
    secretFields: z.array(z.string()),
    problem: z.string().optional(),
  })),
  hooks: z.array(z.object({ event: z.string(), matcher: z.string().nullable(), command: z.string() })),
  skippedHooks: z.array(z.string()),
  permissions: z.object({ allow: z.number(), deny: z.number(), ask: z.number() }),
  memory: z.boolean(),
  plugins: z.array(z.object({ id: z.string(), available: z.boolean() })),
});

export const ClaudeImportBodySchema = z.object({
  mcpServers: z.array(z.string()).optional(),
  hooks: z.boolean().optional(),
  permissions: z.boolean().optional(),
  memory: z.boolean().optional(),
  plugins: z.array(z.string()).optional(),
});

export const ClaudeImportReportSchema = z.object({
  mcpServers: z.array(z.string()),
  hooks: z.number(),
  permissions: z.number(),
  memory: z.boolean(),
  plugins: z.array(z.string()),
  secretsMoved: z.number(),
  notes: z.array(z.string()),
});

export const WorkspaceTrustResponseSchema = z.object({
  path: z.string(),
  state: z.enum(["not_needed", "trusted", "untrusted", "changed"]),
  fingerprint: z.string().nullable(),
  hooks: z.array(z.object({ event: z.string(), matcher: z.string().nullable(), command: z.string() })),
  mcpServers: z.array(z.object({
    name: z.string(),
    type: z.string(),
    target: z.string(),
    envNames: z.array(z.string()),
  })),
  customProviders: z.array(z.object({ id: z.string(), displayName: z.string(), baseUrl: z.string() })),
  lspServers: z.array(z.object({ name: z.string(), command: z.string(), extensions: z.array(z.string()) })),
  permissionMode: z.string().nullable(),
  allowRules: z.array(z.string()),
  denyRules: z.array(z.string()),
});
export const WorkspaceTrustBodySchema = z.object({ fingerprint: z.string().min(1) });

export const LspServerViewSchema = z.object({
  id: z.string(),
  command: z.string(),
  source: z.enum(["built-in", "plugin", "user", "project"]),
  extensions: z.array(z.string()),
  available: z.boolean(),
  running: z.boolean(),
  install: z.string().optional(),
});
export const LspServersResponseSchema = z.object({
  servers: z.array(LspServerViewSchema),
  warnings: z.array(z.string()),
});
export type LspServersResponse = z.infer<typeof LspServersResponseSchema>;

export const TerminalCreateBodySchema = z.object({
  cols: z.number().int().min(10).max(500).optional(),
  rows: z.number().int().min(4).max(200).optional(),
});
export const TerminalCreateResponseSchema = z.object({
  id: z.string(),
  shell: z.string(),
  /** false = plain pipes: the client echoes and sends whole lines */
  pty: z.boolean(),
});
export const TerminalInputBodySchema = z.object({ data: z.string().max(1_000_000) });
export const TerminalResizeBodySchema = z.object({
  cols: z.number().int().min(10).max(500),
  rows: z.number().int().min(4).max(200),
});

export const BrowserStatusResponseSchema = z.object({
  open: z.boolean(),
  url: z.string().nullable(),
  title: z.string().nullable(),
  width: z.number(),
  height: z.number(),
  error: z.string().optional(),
});
export const BrowserNavigateBodySchema = z.object({ url: z.string().min(1) });
export const BrowserActionBodySchema = z.discriminatedUnion("action", [
  z.object({ action: z.literal("click"), x: z.number(), y: z.number() }),
  z.object({ action: z.literal("type"), text: z.string() }),
  z.object({ action: z.literal("press"), key: z.string().min(1) }),
  z.object({ action: z.literal("scroll"), deltaY: z.number() }),
  z.object({ action: z.literal("back") }),
  z.object({ action: z.literal("forward") }),
  z.object({ action: z.literal("reload") }),
]);

/** A point in the shared page's viewport (1280×800), not the panel's pixels. */
export const BrowserSelectBodySchema = z.object({
  x: z.number().min(0).max(10_000),
  y: z.number().min(0).max(10_000),
});

/**
 * What the user picked in the Browser panel. It is deliberately small: the
 * selector is enough for the agent to act, and the rest helps it describe the
 * change without another round-trip.
 */
export const BrowserSelectionSchema = z.object({
  url: z.string(),
  title: z.string(),
  selector: z.string(),
  tag: z.string(),
  id: z.string().nullable(),
  classes: z.array(z.string()),
  role: z.string().nullable(),
  name: z.string().nullable(),
  text: z.string(),
  html: z.string(),
  rect: z.object({
    x: z.number(),
    y: z.number(),
    width: z.number(),
    height: z.number(),
  }),
  styles: z.object({
    color: z.string(),
    backgroundColor: z.string(),
    fontFamily: z.string(),
    fontSize: z.string(),
    fontWeight: z.string(),
    lineHeight: z.string(),
    display: z.string(),
    position: z.string(),
    borderRadius: z.string(),
  }),
});
export const BrowserSelectionResponseSchema = z.object({ selection: BrowserSelectionSchema });

export type OutputStylesResponse = z.infer<typeof OutputStylesResponseSchema>;
export type MemoryResponse = z.infer<typeof MemoryResponseSchema>;
export type StatusLineResponse = z.infer<typeof StatusLineResponseSchema>;
export type ScheduleView = z.infer<typeof ScheduleViewSchema>;
export type SchedulesResponse = z.infer<typeof SchedulesResponseSchema>;
export type ScheduleCreateBody = z.infer<typeof ScheduleCreateBodySchema>;
export type WorkspaceRecentResponse = z.infer<typeof WorkspaceRecentResponseSchema>;
export type GlobalHomeResponse = z.infer<typeof GlobalHomeResponseSchema>;
export type RouterView = z.infer<typeof RouterViewSchema>;
export type RouterPutBody = z.infer<typeof RouterPutBodySchema>;
export type WorkspaceBrowseResponse = z.infer<typeof WorkspaceBrowseResponseSchema>;
export type BackgroundProcessesResponse = z.infer<typeof BackgroundProcessesResponseSchema>;
export type ProviderDirectoryResponse = z.infer<typeof ProviderDirectoryResponseSchema>;
export type ProviderAddBody = z.infer<typeof ProviderAddBodySchema>;
export type ConnectorsResponse = z.infer<typeof ConnectorsResponseSchema>;
export type ConnectorAddBody = z.infer<typeof ConnectorAddBodySchema>;
export type PluginView = z.infer<typeof PluginViewSchema>;
export type HookView = z.infer<typeof HookViewSchema>;
export type ExtensionsResponse = z.infer<typeof ExtensionsResponseSchema>;
export type SkillCreateBody = z.infer<typeof SkillCreateBodySchema>;
export type HookCreateBody = z.infer<typeof HookCreateBodySchema>;
export type ClaudeImportPreviewView = z.infer<typeof ClaudeImportPreviewSchema>;
export type ClaudeImportBody = z.infer<typeof ClaudeImportBodySchema>;
export type ClaudeImportReportView = z.infer<typeof ClaudeImportReportSchema>;
export type MarketplacesResponse = z.infer<typeof MarketplacesResponseSchema>;
export type WorkspaceTrustResponse = z.infer<typeof WorkspaceTrustResponseSchema>;
export type TerminalCreateResponse = z.infer<typeof TerminalCreateResponseSchema>;
export type BrowserStatusResponse = z.infer<typeof BrowserStatusResponseSchema>;
export type BrowserActionBody = z.infer<typeof BrowserActionBodySchema>;
export type BrowserSelectBody = z.infer<typeof BrowserSelectBodySchema>;
export type BrowserSelection = z.infer<typeof BrowserSelectionSchema>;
export type BrowserSelectionResponse = z.infer<typeof BrowserSelectionResponseSchema>;
