/**
 * Typed client for the local harness server (spec 14 / master §10.1).
 *
 * The UI only ever talks to the same origin: Vite proxies `/api` in dev and the
 * packaged server serves the built assets in production. Types are imported
 * from `@harness-studio/shared` (type-only) so runtime code stays dependency
 * free — the server remains the single source of schema truth in Phase 6.
 */
import type {
  BackgroundProcessesResponse,
  BrowserActionBody,
  WorkspaceBrowseResponse,
  GlobalHomeResponse,
  RouterPutBody,
  RouterView,
  WorkspaceRecentResponse,
  BrowserSelectionResponse,
  BrowserStatusResponse,
  CatalogResponse,
  ClaudeImportBody,
  ClaudeImportPreviewView,
  ClaudeImportReportView,
  ConnectorAddBody,
  ConnectorsResponse,
  ExtensionsResponse,
  MemoryResponse,
  OutputStylesResponse,
  ProviderAddBody,
  ProviderDirectoryResponse,
  ScheduleCreateBody,
  SchedulesResponse,
  ScheduleView,
  StatusLineResponse,
  HealthResponse,
  HookCreateBody,
  LspServersResponse,
  MarketplacesResponse,
  PluginView,
  SkillCreateBody,
  TerminalCreateResponse,
  WorkspaceTrustResponse,
  McpAddBody,
  McpListResponse,
  McpRestartResponse,
  OkResponse,
  PermissionResolutionBody,
  PermissionResolutionResponse,
  ProviderCustomBody,
  ProviderCustomResponse,
  ProviderListResponse,
  ProviderTestBody,
  ProviderTestResponse,
  QuestionResolutionBody,
  QuestionResolutionResponse,
  SessionAbortResponse,
  SessionBackgroundResponse,
  SessionSendNowResponse,
  SessionCompactBody,
  SessionCompactResponse,
  SessionCreateBody,
  SessionCreateResponse,
  SessionDetailResponse,
  SessionForkResponse,
  SessionListResponse,
  SessionMessagesBody,
  SessionMessagesResponse,
  SessionPatchBody,
  SessionRevertBody,
  SessionRevertResponse,
  SessionUploadResponse,
  VaultKeyBody,
  VaultListResponse,
  VaultWriteResponse,
  WorkspaceFilesResponse,
  WorkspaceGetResponse,
} from "@harness-studio/shared";

export class ApiError extends Error {
  readonly status: number;
  readonly code: string;

  constructor(status: number, code: string, message: string) {
    super(message);
    this.name = "ApiError";
    this.status = status;
    this.code = code;
  }
}

async function parseResponse<T>(response: Response): Promise<T> {
  const text = await response.text();
  let parsed: unknown = null;
  if (text.length > 0) {
    try {
      parsed = JSON.parse(text) as unknown;
    } catch {
      throw new ApiError(response.status, "response.not_json", text.slice(0, 200));
    }
  }

  if (!response.ok) {
    const envelope = parsed as { error?: { code?: string; message?: string } } | null;
    throw new ApiError(
      response.status,
      envelope?.error?.code ?? "http." + response.status,
      envelope?.error?.message ?? response.statusText,
    );
  }
  return parsed as T;
}

async function call<T>(method: string, path: string, body?: unknown): Promise<T> {
  let response: Response;
  try {
    response = await fetch(path, {
      method,
      headers: body === undefined ? { accept: "application/json" } : {
        accept: "application/json",
        "content-type": "application/json",
      },
      ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    });
  } catch (cause) {
    throw new ApiError(0, "network.unreachable", (cause as Error).message);
  }

  return parseResponse<T>(response);
}

function query(params: Record<string, string | number | undefined>): string {
  const search = new URLSearchParams();
  for (const [key, value] of Object.entries(params)) {
    if (value !== undefined && value !== "") search.set(key, String(value));
  }
  const text = search.toString();
  return text.length > 0 ? "?" + text : "";
}

export const api = {
  health: () => call<HealthResponse>("GET", "/api/health"),

  workspace: () => call<WorkspaceGetResponse>("GET", "/api/workspace"),
  setWorkspace: (path: string, create = false) =>
    call<WorkspaceGetResponse>("PUT", "/api/workspace", { path, ...(create ? { create } : {}) }),
  workspaceRecent: () => call<WorkspaceRecentResponse>("GET", "/api/workspace/recent"),
  globalHome: () => call<GlobalHomeResponse>("GET", "/api/global-home"),
  router: () => call<RouterView>("GET", "/api/router"),
  saveRouter: (body: RouterPutBody) => call<RouterView>("PUT", "/api/router", body),
  bridgeConfig: () => call<{ text: string }>("GET", "/api/bridge/config"),
  connectAllMcpApps: () => call<{ text: string }>("POST", "/api/bridge/connect-all"),
  workspaceBrowse: (path?: string) =>
    call<WorkspaceBrowseResponse>("GET", "/api/workspace/browse" + query({ path })),
  processes: () => call<BackgroundProcessesResponse>("GET", "/api/processes"),
  stopProcess: (id: string) => call<OkResponse>("POST", "/api/processes/" + encodeURIComponent(id) + "/stop"),
  cancelQueued: (id: string, queuedId: string) =>
    call<OkResponse>("DELETE", "/api/sessions/" + encodeURIComponent(id) + "/queue/" + encodeURIComponent(queuedId)),
  files: (q: string, limit = 20) =>
    call<WorkspaceFilesResponse>("GET", "/api/workspace/files" + query({ q, limit })),

  workspaceTrust: () => call<WorkspaceTrustResponse>("GET", "/api/workspace/trust"),
  trustWorkspace: (fingerprint: string) =>
    call<WorkspaceTrustResponse>("POST", "/api/workspace/trust", { fingerprint }),
  revokeWorkspaceTrust: () => call<WorkspaceTrustResponse>("DELETE", "/api/workspace/trust"),

  catalog: () => call<CatalogResponse>("GET", "/api/catalog"),

  providers: () => call<ProviderListResponse>("GET", "/api/providers"),
  testProvider: (id: string, body: ProviderTestBody = {}) =>
    call<ProviderTestResponse>("POST", "/api/providers/" + encodeURIComponent(id) + "/test", body),
  customProvider: (body: ProviderCustomBody) =>
    call<ProviderCustomResponse>("POST", "/api/providers/custom", body),
  providerDirectory: () => call<ProviderDirectoryResponse>("GET", "/api/providers/directory"),
  addProvider: (body: ProviderAddBody) => call<ProviderCustomResponse>("POST", "/api/providers", body),
  removeProvider: (id: string) => call<OkResponse>("DELETE", "/api/providers/" + encodeURIComponent(id)),

  outputStyles: () => call<OutputStylesResponse>("GET", "/api/output-styles"),
  lspServers: () => call<LspServersResponse>("GET", "/api/lsp"),
  memory: () => call<MemoryResponse>("GET", "/api/memory"),
  clearMemory: () => call<OkResponse>("DELETE", "/api/memory"),
  statusLine: (id: string) => call<StatusLineResponse>("GET", "/api/sessions/" + encodeURIComponent(id) + "/status-line"),
  schedules: () => call<SchedulesResponse>("GET", "/api/schedules"),
  addSchedule: (body: ScheduleCreateBody) => call<ScheduleView>("POST", "/api/schedules", body),
  setScheduleEnabled: (id: string, enabled: boolean) => call<ScheduleView>("PATCH", "/api/schedules/" + encodeURIComponent(id), { enabled }),
  deleteSchedule: (id: string) => call<OkResponse>("DELETE", "/api/schedules/" + encodeURIComponent(id)),
  runSchedule: (id: string) => call<ScheduleView>("POST", "/api/schedules/" + encodeURIComponent(id) + "/run"),
  setPluginOptions: (name: string, values: Record<string, string>) =>
    call<OkResponse>("PUT", "/api/extensions/plugins/" + encodeURIComponent(name) + "/options", { values }),

  connectors: () => call<ConnectorsResponse>("GET", "/api/connectors"),
  addConnector: (body: ConnectorAddBody) => call<McpListResponse["servers"][number]>("POST", "/api/connectors", body),
  signOutMcp: (name: string) => call<OkResponse>("POST", "/api/mcp/" + encodeURIComponent(name) + "/sign-out"),
  saveMcpSecret: (keyId: string, value: string) => call<OkResponse>("PUT", "/api/mcp/secrets/" + encodeURIComponent(keyId), { value }),

  sessions: (workspace?: string) =>
    call<SessionListResponse>("GET", "/api/sessions" + query({ workspace })),
  createSession: (body: SessionCreateBody) =>
    call<SessionCreateResponse>("POST", "/api/sessions", body),
  session: (id: string) =>
    call<SessionDetailResponse>("GET", "/api/sessions/" + encodeURIComponent(id)),
  patchSession: (id: string, body: SessionPatchBody) =>
    call<OkResponse>("PATCH", "/api/sessions/" + encodeURIComponent(id), body),
  deleteSession: (id: string) =>
    call<OkResponse>("DELETE", "/api/sessions/" + encodeURIComponent(id)),
  fork: (id: string, fromMessageId: string) =>
    call<SessionForkResponse>("POST", "/api/sessions/" + encodeURIComponent(id) + "/fork", {
      fromMessageId,
    }),
  sendMessage: (id: string, body: SessionMessagesBody) =>
    call<SessionMessagesResponse>("POST", "/api/sessions/" + encodeURIComponent(id) + "/messages", body),
  /** Copies one File from the system picker into the session's workspace. */
  uploadFile: async (id: string, file: File): Promise<SessionUploadResponse> => {
    const path =
      "/api/sessions/" +
      encodeURIComponent(id) +
      "/uploads" +
      query({ name: file.name, type: file.type.startsWith("image/") ? "image" : "file" });
    let response: Response;
    try {
      response = await fetch(path, {
        method: "POST",
        headers: { accept: "application/json", "content-type": "application/octet-stream" },
        body: file,
      });
    } catch (cause) {
      throw new ApiError(0, "network.unreachable", (cause as Error).message);
    }
    return parseResponse<SessionUploadResponse>(response);
  },
  deleteUpload: (id: string, name: string) =>
    call<OkResponse>(
      "DELETE",
      "/api/sessions/" + encodeURIComponent(id) + "/uploads/" + encodeURIComponent(name),
    ),
  abort: (id: string) =>
    call<SessionAbortResponse>("POST", "/api/sessions/" + encodeURIComponent(id) + "/abort"),
  moveToBackground: (id: string) =>
    call<SessionBackgroundResponse>("POST", "/api/sessions/" + encodeURIComponent(id) + "/background"),
  sendNow: (id: string) =>
    call<SessionSendNowResponse>("POST", "/api/sessions/" + encodeURIComponent(id) + "/send-now"),
  compact: (id: string, body: SessionCompactBody = {}) =>
    call<SessionCompactResponse>("POST", "/api/sessions/" + encodeURIComponent(id) + "/compact", body),
  revert: (id: string, body: SessionRevertBody) =>
    call<SessionRevertResponse>("POST", "/api/sessions/" + encodeURIComponent(id) + "/revert", body),

  resolvePermission: (requestId: string, body: PermissionResolutionBody) =>
    call<PermissionResolutionResponse>(
      "POST",
      "/api/permissions/" + encodeURIComponent(requestId),
      body,
    ),
  resolveQuestion: (questionId: string, body: QuestionResolutionBody) =>
    call<QuestionResolutionResponse>(
      "POST",
      "/api/questions/" + encodeURIComponent(questionId),
      body,
    ),

  mcp: () => call<McpListResponse>("GET", "/api/mcp"),
  addMcp: (body: McpAddBody) => call<McpListResponse>("POST", "/api/mcp", body),
  restartMcp: (name: string) =>
    call<McpRestartResponse>("POST", "/api/mcp/" + encodeURIComponent(name) + "/restart"),
  deleteMcp: (name: string) => call<OkResponse>("DELETE", "/api/mcp/" + encodeURIComponent(name)),

  vaultKeys: () => call<VaultListResponse>("GET", "/api/vault/keys"),
  writeVaultKey: (body: VaultKeyBody) => call<VaultWriteResponse>("POST", "/api/vault/keys", body),
  deleteVaultKey: (keyId: string) =>
    call<OkResponse>("DELETE", "/api/vault/keys/" + encodeURIComponent(keyId)),

  userSettings: () => call<{ settings: Record<string, unknown> }>("GET", "/api/settings?scope=user"),
  saveUserSettings: (settings: Record<string, unknown>) =>
    call<{ settings: Record<string, unknown> }>("PUT", "/api/settings?scope=user", { settings }),

  marketplaces: () => call<MarketplacesResponse>("GET", "/api/extensions/marketplaces"),
  addMarketplace: (source: string) => call<OkResponse>("POST", "/api/extensions/marketplaces", { source }),
  installFromMarketplace: (source: string) => call<PluginView>("POST", "/api/extensions/marketplaces/install", { source }),

  extensions: () => call<ExtensionsResponse>("GET", "/api/extensions"),
  addSkill: (body: SkillCreateBody) => call<OkResponse>("POST", "/api/extensions/skills", body),
  deleteSkill: (id: string) =>
    call<OkResponse>("DELETE", "/api/extensions/skills/" + encodeURIComponent(id)),
  installPlugin: (source: string) => call<PluginView>("POST", "/api/extensions/plugins", { source }),
  setPluginEnabled: (name: string, enabled: boolean) =>
    call<OkResponse>("PATCH", "/api/extensions/plugins/" + encodeURIComponent(name), { enabled }),
  removePlugin: (name: string) =>
    call<OkResponse>("DELETE", "/api/extensions/plugins/" + encodeURIComponent(name)),
  addHook: (body: HookCreateBody) => call<OkResponse>("POST", "/api/extensions/hooks", body),
  deleteHook: (index: number) => call<OkResponse>("DELETE", "/api/extensions/hooks/" + index),
  claudeImportPreview: () => call<ClaudeImportPreviewView>("GET", "/api/extensions/import/claude"),
  claudeImport: (body: ClaudeImportBody) =>
    call<ClaudeImportReportView>("POST", "/api/extensions/import/claude", body),

  createTerminal: (cols: number, rows: number) =>
    call<TerminalCreateResponse>("POST", "/api/terminals", { cols, rows }),
  terminalInput: (id: string, data: string) =>
    call<OkResponse>("POST", "/api/terminals/" + encodeURIComponent(id) + "/input", { data }),
  terminalResize: (id: string, cols: number, rows: number) =>
    call<OkResponse>("POST", "/api/terminals/" + encodeURIComponent(id) + "/resize", { cols, rows }),
  closeTerminal: (id: string) =>
    call<OkResponse>("DELETE", "/api/terminals/" + encodeURIComponent(id)),

  browserStatus: () => call<BrowserStatusResponse>("GET", "/api/browser"),
  browserNavigate: (url: string) =>
    call<BrowserStatusResponse>("POST", "/api/browser/navigate", { url }),
  browserAction: (body: BrowserActionBody) =>
    call<BrowserStatusResponse>("POST", "/api/browser/action", body),
  browserSelect: (x: number, y: number) =>
    call<BrowserSelectionResponse>("POST", "/api/browser/select", { x, y }),
  browserClearSelection: () => call<OkResponse>("DELETE", "/api/browser/selection"),
};
