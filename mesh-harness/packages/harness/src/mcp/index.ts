/** MCP client manager (spec 8) barrel exports. */
export { McpManager, bridgedToolName, sanitizeMcpName } from "./manager.js";
export type { McpServerStatus, BridgedToolInfo, McpServerHealth, McpManagerOptions } from "./manager.js";
export {
  parseMcpServers,
  resolveSecretRefs,
  StdioServerConfigSchema,
  HttpClientConfigSchema,
  McpServerConfigSchema,
  McpServersMapSchema,
} from "./config.js";
export type {
  McpServerConfig,
  McpServersMap,
  StdioServerConfig,
  HttpClientConfig,
  SecretResolver,
} from "./config.js";
export { McpOAuthProvider, oauthKeyId, type OAuthStore } from "./oauth.js";
export { CONNECTOR_DIRECTORY, type DirectoryConnector } from "./directory.js";
export { validateDraft07 } from "./validate.js";
export type { SchemaError } from "./validate.js";
