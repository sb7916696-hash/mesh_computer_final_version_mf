/**
 * @harness-studio/server — Fastify HTTP/SSE API, Key Vault, SQLite persistence.
 *
 * Binds to 127.0.0.1:4747 by default (never 0.0.0.0 unless `--host` is passed
 * together with an auth token). API keys only live in the vault (OS credential
 * store, encrypted-file fallback); they never appear in logs, the database,
 * config files, or event streams.
 */
export { buildApp, type BuildAppOptions, type BuiltApp } from "./app.js";
export {
  createContext,
  loadCustomProfiles,
  type ContextOptions,
  type ServerConfig,
  type ServerContext,
} from "./context.js";
export { ApiError, type ApiErrorBody } from "./errors.js";
export { AuthGuard, createAuthHook, isLoopbackAddress, type AuthConfig } from "./middleware/auth.js";
export { SettingsController, customProfilesFromSettings, deepMerge, readJson } from "./settings.js";
export { WorkspaceController, fuzzyScore, requireDirectory } from "./workspace.js";

// SSE hub
export { SseHub, DEFAULT_RING_SIZE, DEFAULT_HEARTBEAT_MS, type SseSink, type SnapshotEvent, type SubscribeOptions } from "./hub/hub.js";
export { SseTranslator, type SseEvent } from "./hub/translator.js";

// Session runtime
export { RuntimeManager, SessionRuntime, providerCatalog, type CustomProviderProfile, type RuntimeDeps } from "./session/manager.js";

// MCP
export { McpController, type McpControllerOptions } from "./mcp/controller.js";

// Vault
export {
  Vault,
  VaultUnavailableError,
  MemorySecretStore,
  defaultDataDir,
  type VaultOptions,
  type VaultStatus,
} from "./vault/vault.js";
export { globalRedactor, Redactor } from "./vault/redactor.js";
export { createLogger, formatLogLine, LOG_FILE_MAX_BYTES, type Logger, type LogLevel } from "./logging.js";
export type { SecretStore, StorageBackend, VaultEntry, VaultWriteResult } from "./vault/secret-store.js";

// Routes (exported for focused tests)
export { registerRoutes } from "./routes/index.js";
export { registerHealthWorkspaceRoutes } from "./routes/health-workspace.js";
export { registerSessionRoutes } from "./routes/sessions.js";
export { registerEventRoutes } from "./routes/events.js";
export { registerProviderRoutes } from "./routes/providers.js";
export { registerVaultRoutes } from "./routes/vault.js";
export { registerMcpRoutes } from "./routes/mcp.js";
export { registerCatalogRoutes } from "./routes/catalog.js";
export { registerSettingsRoutes } from "./routes/settings.js";
