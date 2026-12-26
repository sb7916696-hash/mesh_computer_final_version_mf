/**
 * Route registry (spec 14). Every module is a thin transport adapter over
 * `ServerContext`; ordering is irrelevant because Fastify matches exact paths.
 */
import type { FastifyInstance } from "fastify";
import type { ServerContext } from "../context.js";
import { registerCatalogRoutes } from "./catalog.js";
import { registerEventRoutes } from "./events.js";
import { registerExtensionRoutes } from "./extensions.js";
import { registerFeatureRoutes } from "./features.js";
import { registerPanelRoutes } from "./panels.js";
import { registerHealthWorkspaceRoutes } from "./health-workspace.js";
import { registerMcpRoutes } from "./mcp.js";
import { registerProviderRoutes } from "./providers.js";
import { registerRouterRoutes } from "./router.js";
import { registerSessionRoutes } from "./sessions.js";
import { registerSettingsRoutes } from "./settings.js";
import { registerVaultRoutes } from "./vault.js";

export function registerRoutes(app: FastifyInstance, ctx: ServerContext): void {
  registerHealthWorkspaceRoutes(app, ctx);
  registerSessionRoutes(app, ctx);
  registerEventRoutes(app, ctx);
  registerProviderRoutes(app, ctx);
  registerVaultRoutes(app, ctx);
  registerMcpRoutes(app, ctx);
  registerCatalogRoutes(app, ctx);
  registerSettingsRoutes(app, ctx);
  registerExtensionRoutes(app, ctx);
  registerPanelRoutes(app, ctx);
  registerFeatureRoutes(app, ctx);
  registerRouterRoutes(app, ctx);
}
