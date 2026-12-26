/**
 * REST API DTOs (spec 14 / master §10.1) — shared zod schemas for
 * request/response validation across server and CLI.
 */
import { z } from "zod";

// ==== Health & Workspace ====
export const HealthResponseSchema = z.object({
  status: z.literal("ok"),
  version: z.string(),
  workspace: z.string().nullable(),
  keyringBackend: z.enum(["os-keyring", "encrypted-file", "unavailable"]),
  ripgrep: z.boolean(),
  uptimeMs: z.number(),
});

export const WorkspaceGetResponseSchema = z.object({
  path: z.string(),
  gitBranch: z.string().nullable(),
  gitStatus: z.string().nullable(),
  agentsMd: z.boolean(),
  claudeMd: z.boolean(),
});

export const WorkspacePutBodySchema = z.object({
  path: z.string().min(1),
  /** Make the folder if it doesn't exist yet. */
  create: z.boolean().optional(),
});

export const WorkspaceFilesQuerySchema = z.object({
  q: z.string().optional(),
  limit: z.coerce.number().int().min(1).max(100).default(20),
});

export const WorkspaceFilesResponseSchema = z.object({
  files: z.array(z.object({
    path: z.string(),
    type: z.enum(["file", "directory"]),
    size: z.number().optional(),
    symbols: z.array(z.string()).optional(),
  })),
});

// ==== Sessions ====
export const SessionListResponseSchema = z.object({
  sessions: z.array(z.object({
    id: z.string(),
    title: z.string().nullable(),
    mode: z.string().nullable(),
    providerId: z.string().nullable(),
    modelId: z.string().nullable(),
    updatedAt: z.number(),
    tokensIn: z.number(),
    tokensOut: z.number(),
    costUsd: z.number().nullable(),
  })),
});

export const SessionCreateBodySchema = z.object({
  workspacePath: z.string().min(1),
  title: z.string().optional(),
  mode: z.enum(["default", "auto", "acceptEdits", "plan", "bypass"]).optional(),
  providerId: z.string().optional(),
  modelId: z.string().optional(),
  agentName: z.string().optional(),
  /** Runs the session in a new git worktree of this name, on its own branch. */
  worktree: z.string().regex(/^[\w.-]+$/, "Use letters, digits, dots, hyphens and underscores").optional(),
});

export const SessionCreateResponseSchema = z.object({
  id: z.string(),
  title: z.string().nullable(),
  mode: z.string(),
  providerId: z.string().nullable(),
  modelId: z.string().nullable(),
  createdAt: z.number(),
});

export const SessionPatchBodySchema = z.object({
  title: z.string().optional(),
  mode: z.enum(["default", "auto", "acceptEdits", "plan", "bypass"]).optional(),
  providerId: z.string().optional(),
  modelId: z.string().optional(),
  agentName: z.string().optional(),
});

export const SessionForkBodySchema = z.object({
  fromMessageId: z.string().min(1),
});

export const SessionForkResponseSchema = z.object({
  id: z.string(),
});

export const SessionMessagesBodySchema = z.object({
  content: z.string().min(1),
  attachments: z.array(z.object({
    type: z.enum(["file", "image"]),
    path: z.string().min(1),
    lineRange: z.tuple([z.number().int(), z.number().int()]).optional(),
  })).optional(),
  modeOverride: z.enum(["default", "auto", "acceptEdits", "plan", "bypass"]).optional(),
});

export const SessionMessagesResponseSchema = z.object({
  turnId: z.string(),
  /** Sent while a run was going: it is picked up at the run's next step. */
  queued: z.boolean().optional(),
});

/** A file copied from the user's computer into the session's upload folder. */
export const SessionUploadBodySchema = z.object({
  name: z.string().min(1).max(255),
  type: z.enum(["file", "image"]).optional(),
});

export const SessionUploadResponseSchema = z.object({
  name: z.string(),
  /** Workspace-relative, forward-slash path the tools can open. */
  path: z.string(),
  size: z.number().int().nonnegative(),
  type: z.enum(["file", "image"]),
});

export const SessionAbortResponseSchema = z.object({
  aborted: z.boolean(),
});

export const SessionBackgroundResponseSchema = z.object({
  /** How many running commands moved to the background. */
  moved: z.number().int().nonnegative(),
});

export const SessionSendNowResponseSchema = z.object({
  moved: z.number().int().nonnegative(),
  /** Nothing could move, so the run was interrupted and the messages go next. */
  interrupted: z.boolean(),
});

export const SessionCompactBodySchema = z.object({
  focusInstructions: z.string().optional(),
});

export const SessionCompactResponseSchema = z.object({
  beforeTokens: z.number(),
  afterTokens: z.number(),
  droppedMessages: z.number(),
});

export const SessionRevertBodySchema = z.object({
  checkpointId: z.string().min(1),
});

export const SessionRevertResponseSchema = z.object({
  restored: z.array(z.string()),
  deleted: z.array(z.string()),
});

export const SessionDetailResponseSchema = z.object({
  id: z.string(),
  workspace: z.string(),
  title: z.string().nullable(),
  mode: z.string(),
  providerId: z.string().nullable(),
  modelId: z.string().nullable(),
  agentName: z.string().nullable(),
  createdAt: z.number(),
  updatedAt: z.number(),
  busy: z.boolean(),
  turnId: z.string().nullable(),
  messages: z.array(z.object({
    id: z.string(),
    role: z.enum(["user", "assistant", "system"]),
    seq: z.number(),
    blocks: z.array(z.unknown()),
  })),
  toolCalls: z.array(z.record(z.string(), z.unknown())),
  todos: z.array(z.object({
    id: z.string(),
    content: z.string(),
    status: z.enum(["pending", "in_progress", "completed"]),
    priority: z.enum(["high", "medium", "low"]),
    seq: z.number(),
  })),
  checkpoints: z.array(z.object({
    ckptId: z.string(),
    turnId: z.string().nullable(),
    createdAt: z.number(),
    files: z.number(),
  })),
  pendingApprovals: z.array(z.object({
    requestId: z.string(),
    sessionId: z.string(),
    toolCallId: z.string(),
    toolName: z.string(),
    input: z.unknown(),
    diffPreview: z.string().optional(),
    reason: z.string(),
    suggestedRule: z.string(),
  })),
  pendingQuestions: z.array(z.object({
    questionId: z.string(),
    toolCallId: z.string(),
    payload: z.object({
      question: z.string(),
      options: z.array(z.string()),
      multiple: z.boolean(),
      freeText: z.string().nullable().optional(),
    }),
  })),
  queuedMessages: z.array(z.object({ id: z.string(), text: z.string(), kind: z.enum(["message", "command"]) })).optional(),
  pendingPlans: z.array(z.object({
    requestId: z.string(),
    toolCallId: z.string(),
    planMarkdown: z.string(),
    version: z.number(),
  })),
  usage: z.object({
    inputTokens: z.number(),
    outputTokens: z.number(),
    costUsd: z.number().nullable(),
  }),
  permissions: z.array(z.record(z.string(), z.unknown())),
});

/** Generic acknowledgement for delete/rename style endpoints. */
export const OkResponseSchema = z.object({
  ok: z.boolean(),
});

export const SessionEventsQuerySchema = z.object({
  lastEventId: z.coerce.number().int().min(0).optional(),
});

// ==== Permissions ====
export const PermissionResolutionBodySchema = z.object({
  decision: z.enum(["allow_once", "allow_session", "allow_project", "deny"]),
  updatedInput: z.unknown().optional(),
  feedback: z.string().optional(),
});

export const PermissionResolutionResponseSchema = z.object({
  resolved: z.boolean(),
});

// ==== Questions / Plan ====
export const QuestionResolutionBodySchema = z.object({
  answers: z.record(z.string(), z.union([z.string(), z.array(z.string())])).optional(),
  approved: z.boolean().optional(),
  editedPlan: z.string().optional(),
  nextMode: z.enum(["default", "acceptEdits"]).optional(),
});

export const QuestionResolutionResponseSchema = z.object({
  resolved: z.boolean(),
});

// ==== Providers ====
export const ProviderListResponseSchema = z.object({
  providers: z.array(z.object({
    id: z.string(),
    displayName: z.string(),
    status: z.enum(["connected", "error", "unconfigured"]),
    keyHint: z.string().nullable(),
    models: z.array(z.object({
      id: z.string(),
      /** human label from the provider ("… (free)" for zero-cost models) */
      displayName: z.string().optional(),
      contextWindow: z.number(),
      maxOutputTokens: z.number(),
      supportsVision: z.boolean(),
      supportsTools: z.boolean(),
      supportsThinking: z.boolean(),
      /** USD per 1M input tokens (omitted when the model has no public pricing). */
      inputCostPerMTok: z.number().optional(),
      /** USD per 1M output tokens (omitted when the model has no public pricing). */
      outputCostPerMTok: z.number().optional(),
    })),
  })),
});

export const ProviderTestBodySchema = z.object({
  modelId: z.string().optional(),
});

export const ProviderTestResponseSchema = z.object({
  ok: z.boolean(),
  latencyMs: z.number().optional(),
  error: z.string().optional(),
});

export const ProviderCustomBodySchema = z.object({
  id: z.string().min(1),
  displayName: z.string().min(1),
  baseUrl: z.string().url(),
  apiKeyEnv: z.string().optional(), // vault key id
  models: z.array(z.object({
    id: z.string(),
    contextWindow: z.number().optional(),
    maxOutputTokens: z.number().optional(),
    supportsVision: z.boolean().optional(),
    supportsTools: z.boolean().optional(),
    supportsThinking: z.boolean().optional(),
    /** USD per 1M input tokens (omitted when the model has no public pricing). */
    inputCostPerMTok: z.number().optional(),
    /** USD per 1M output tokens (omitted when the model has no public pricing). */
    outputCostPerMTok: z.number().optional(),
  })).optional(),
});

// ==== Vault ====
export const VaultKeyBodySchema = z.object({
  keyId: z.string().min(1).regex(/^(provider|mcp):[A-Za-z0-9_.:-]+$/),
  secret: z.string().min(1),
});

export const VaultWriteResponseSchema = z.object({
  keyId: z.string(),
  configured: z.literal(true),
  hint: z.string(),
  storageBackend: z.enum(["os-keyring", "encrypted-file"]),
});

export const VaultListResponseSchema = z.object({
  keys: z.array(z.object({
    keyId: z.string(),
    updatedAt: z.number(),
    hint: z.string(),
    storageBackend: z.enum(["os-keyring", "encrypted-file"]),
  })),
});

// ==== MCP ====
export const McpServerConfigBodySchema = z.object({
  type: z.enum(["stdio", "streamable-http", "sse", "websocket"]),
  command: z.string().optional(),
  args: z.array(z.string()).optional(),
  env: z.record(z.string(), z.string()).optional(),
  cwd: z.string().optional(),
  url: z.string().optional(),
  headers: z.record(z.string(), z.string()).optional(),
  timeoutMs: z.number().int().min(1000).max(600000).optional(),
  disabled: z.boolean().optional(),
});

export const McpListResponseSchema = z.object({
  servers: z.array(z.object({
    name: z.string(),
    type: z.string(),
    status: z.enum(["connected", "error", "connecting", "disabled", "needs_auth"]),
    tools: z.array(z.object({
      name: z.string(),
      description: z.string(),
      isReadOnly: z.boolean(),
    })),
    error: z.string().optional(),
    /** The service's own sign-in page, while status is needs_auth. */
    authUrl: z.string().optional(),
  })),
});

export const McpAddBodySchema = McpServerConfigBodySchema.extend({
  /** Server name (route-local addition to the config DTO). */
  name: z.string().min(1),
  /** Tokens for its environment. They go to the vault; settings only hold a reference. */
  secretEnv: z.record(z.string().regex(/^[A-Za-z_][A-Za-z0-9_]*$/), z.string().min(1)).optional(),
});

export const McpSecretBodySchema = z.object({ value: z.string().min(1) });

export const McpRestartResponseSchema = z.object({
  status: z.string(),
});

export const ProviderCustomResponseSchema = z.object({
  id: z.string(),
  created: z.boolean(),
});

// ==== Catalog ====
export const CatalogResponseSchema = z.object({
  slashCommands: z.array(z.object({
    name: z.string(),
    description: z.string(),
    source: z.enum(["builtin", "custom", "mcp"]),
    usage: z.string().optional(),
    allowedTools: z.array(z.string()).optional(),
    model: z.string().optional(),
  })),
  subagents: z.array(z.object({
    name: z.string(),
    description: z.string(),
    tools: z.array(z.string()).optional(),
    maxTurns: z.number(),
  })),
  skills: z.array(z.object({
    id: z.string(),
    name: z.string(),
    description: z.string(),
    autoinvoke: z.boolean(),
  })),
  permissionRules: z.array(z.object({
    toolPattern: z.string(),
    effect: z.enum(["allow", "deny", "ask"]),
    source: z.enum(["builtin", "project", "session"]),
  })),
});

// ==== Settings ====
export const SettingsResponseSchema = z.object({
  settings: z.record(z.string(), z.unknown()),
});

export const SettingsUpdateBodySchema = z.object({
  settings: z.record(z.string(), z.unknown()),
});

// ==== Type exports ====
export type HealthResponse = z.infer<typeof HealthResponseSchema>;
export type WorkspaceGetResponse = z.infer<typeof WorkspaceGetResponseSchema>;
export type WorkspacePutBody = z.infer<typeof WorkspacePutBodySchema>;
export type WorkspaceFilesQuery = z.infer<typeof WorkspaceFilesQuerySchema>;
export type WorkspaceFilesResponse = z.infer<typeof WorkspaceFilesResponseSchema>;
export type SessionListResponse = z.infer<typeof SessionListResponseSchema>;
export type SessionCreateBody = z.infer<typeof SessionCreateBodySchema>;
export type SessionCreateResponse = z.infer<typeof SessionCreateResponseSchema>;
export type SessionPatchBody = z.infer<typeof SessionPatchBodySchema>;
export type SessionForkBody = z.infer<typeof SessionForkBodySchema>;
export type SessionForkResponse = z.infer<typeof SessionForkResponseSchema>;
export type SessionMessagesBody = z.infer<typeof SessionMessagesBodySchema>;
export type SessionMessagesResponse = z.infer<typeof SessionMessagesResponseSchema>;
export type SessionAbortResponse = z.infer<typeof SessionAbortResponseSchema>;
export type SessionBackgroundResponse = z.infer<typeof SessionBackgroundResponseSchema>;
export type SessionSendNowResponse = z.infer<typeof SessionSendNowResponseSchema>;
export type SessionDetailResponse = z.infer<typeof SessionDetailResponseSchema>;
export type SessionEventsQuery = z.infer<typeof SessionEventsQuerySchema>;
export type OkResponse = z.infer<typeof OkResponseSchema>;
export type SessionCompactBody = z.infer<typeof SessionCompactBodySchema>;
export type SessionCompactResponse = z.infer<typeof SessionCompactResponseSchema>;
export type SessionRevertBody = z.infer<typeof SessionRevertBodySchema>;
export type SessionRevertResponse = z.infer<typeof SessionRevertResponseSchema>;
export type PermissionResolutionBody = z.infer<typeof PermissionResolutionBodySchema>;
export type PermissionResolutionResponse = z.infer<typeof PermissionResolutionResponseSchema>;
export type QuestionResolutionBody = z.infer<typeof QuestionResolutionBodySchema>;
export type QuestionResolutionResponse = z.infer<typeof QuestionResolutionResponseSchema>;
export type ProviderListResponse = z.infer<typeof ProviderListResponseSchema>;
export type ProviderTestBody = z.infer<typeof ProviderTestBodySchema>;
export type ProviderTestResponse = z.infer<typeof ProviderTestResponseSchema>;
export type SessionUploadResponse = z.infer<typeof SessionUploadResponseSchema>;
export type ProviderCustomBody = z.infer<typeof ProviderCustomBodySchema>;
export type ProviderCustomResponse = z.infer<typeof ProviderCustomResponseSchema>;
export type VaultKeyBody = z.infer<typeof VaultKeyBodySchema>;
export type VaultWriteResponse = z.infer<typeof VaultWriteResponseSchema>;
export type VaultListResponse = z.infer<typeof VaultListResponseSchema>;
export type McpServerConfigBody = z.infer<typeof McpServerConfigBodySchema>;
export type McpAddBody = z.infer<typeof McpAddBodySchema>;
export type McpListResponse = z.infer<typeof McpListResponseSchema>;
export type McpRestartResponse = z.infer<typeof McpRestartResponseSchema>;
export type CatalogResponse = z.infer<typeof CatalogResponseSchema>;
export type SettingsResponse = z.infer<typeof SettingsResponseSchema>;
export type SettingsUpdateBody = z.infer<typeof SettingsUpdateBodySchema>;