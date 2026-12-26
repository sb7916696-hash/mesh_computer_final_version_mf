/**
 * MCP management routes (spec 8/14): list live servers/tools, add or replace a
 * server, delete, and restart. Config secrets stay as `${secret:KEY}` refs.
 */
import type { FastifyInstance } from "fastify";
import { z } from "zod";
import {
  ConnectorAddBodySchema,
  ConnectorsResponseSchema,
  McpAddBodySchema,
  McpListResponseSchema,
  McpRestartResponseSchema,
  McpSecretBodySchema,
  OkResponseSchema,
} from "@harness-studio/shared";
import { CONNECTOR_DIRECTORY } from "@harness-studio/harness";
import type { ServerContext } from "../context.js";
import { notFound, parseBody, parseParams, sendParsed } from "../errors.js";

const NameParams = z.object({ name: z.string().min(1) });
const CallbackQuery = z.object({
  code: z.string().optional(),
  state: z.string().optional(),
  error: z.string().optional(),
  error_description: z.string().optional(),
});

/** The page the browser lands on after signing in. Its text is escaped: it can come from the URL. */
function signInPage(title: string, detail: string): string {
  const escape = (text: string): string =>
    text.replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c] as string);
  return "<!doctype html><meta charset=utf-8><title>THE-VEL</title>" +
    "<body style=\"font:15px system-ui;margin:15vh auto;max-width:420px;padding:0 16px;color:#222\">" +
    "<h1 style=\"font-size:19px\">" + escape(title) + "</h1><p>" + escape(detail) + "</p></body>";
}

export function registerMcpRoutes(app: FastifyInstance, ctx: ServerContext): void {
  app.get("/api/mcp", async (_request, reply) => {
    return sendParsed(reply, McpListResponseSchema, { servers: ctx.mcp.list() });
  });

  app.get("/api/mcp/oauth/callback", async (request, reply) => {
    const query = CallbackQuery.parse(request.query);
    void reply.type("text/html; charset=utf-8");
    if (query.error !== undefined) {
      return reply.send(signInPage("Sign-in cancelled", query.error_description ?? query.error));
    }
    if (query.code === undefined || query.state === undefined) {
      return reply.code(400).send(signInPage("Sign-in failed", "The service sent back an incomplete answer. Try again from Settings."));
    }
    try {
      const name = await ctx.mcp.finishSignIn(query.state, query.code);
      if (name === null) {
        return reply.code(400).send(signInPage("Sign-in failed", "This sign-in link has expired or wasn't started here. Try again from Settings."));
      }
      return reply.send(signInPage("Connected", name + " is connected. You can close this tab and go back to THE-VEL."));
    } catch (e) {
      ctx.log("error", "MCP sign-in failed: " + (e as Error).message);
      return reply.code(502).send(signInPage("Sign-in failed", "The service refused the sign-in. Try again from Settings."));
    }
  });

  app.get("/api/connectors", async (_request, reply) => {
    const live = new Map(ctx.mcp.list().map((s) => [s.name, s]));
    return sendParsed(reply, ConnectorsResponseSchema, {
      connectors: CONNECTOR_DIRECTORY.map((c) => {
        const server = live.get(c.id);
        return {
          ...c,
          added: server !== undefined,
          ...(server !== undefined
            ? {
                status: server.status,
                ...(server.authUrl !== undefined ? { authUrl: server.authUrl } : {}),
                ...(server.error !== undefined ? { error: server.error } : {}),
              }
            : {}),
        };
      }),
    });
  });

  app.post("/api/connectors", async (request, reply) => {
    const { name, url, transport, token } = parseBody(ConnectorAddBodySchema, request.body);
    let headers: Record<string, string> | undefined;
    if (token !== undefined) {
      const keyId = "mcp-token-" + name;
      await ctx.vault.write(keyId, token);
      headers = { Authorization: "Bearer ${secret:" + keyId + "}" };
    }
    const server = await ctx.mcp.addForUser(name, {
      type: transport ?? (/\/sse\/?$/.test(new URL(url).pathname) ? "sse" : "streamable-http"),
      url,
      ...(headers !== undefined ? { headers } : {}),
    });
    void ctx.sessions.fireHook("ConfigChange", { source: "mcp", reason: "connector added: " + name });
    return sendParsed(reply, McpListResponseSchema.shape.servers.element, server, 201);
  });

  // A token a configured server refers to as ${secret:KEY}. Provider keys can't be
  // overwritten this way: their ids hold a colon, which this pattern refuses.
  app.put("/api/mcp/secrets/:key", async (request, reply) => {
    const { key } = parseParams(z.object({ key: z.string().regex(/^[A-Za-z0-9_-]+$/) }), request.params);
    const { value } = parseBody(McpSecretBodySchema, request.body);
    await ctx.vault.write(key, value);
    void ctx.sessions.fireHook("ConfigChange", { source: "mcp", reason: "secret updated: " + key });
    return sendParsed(reply, OkResponseSchema, { ok: true });
  });

  app.post("/api/mcp/:name/sign-out", async (request, reply) => {
    const { name } = parseParams(NameParams, request.params);
    await ctx.mcp.signOut(name);
    void ctx.sessions.fireHook("ConfigChange", { source: "mcp", reason: "signed out: " + name });
    return sendParsed(reply, OkResponseSchema, { ok: true });
  });

  app.post("/api/mcp", async (request, reply) => {
    const { name, secretEnv, ...config } = parseBody(McpAddBodySchema, request.body);
    const env: Record<string, string> = { ...config.env };
    for (const [key, value] of Object.entries(secretEnv ?? {})) {
      const keyId = ("mcp-env-" + name + "-" + key).replace(/[^A-Za-z0-9_-]/g, "_");
      await ctx.vault.write(keyId, value);
      env[key] = "${secret:" + keyId + "}";
    }
    // For the user, in every folder. A project shares its own servers through its settings file.
    const server = await ctx.mcp.addForUser(name, { ...config, ...(Object.keys(env).length > 0 ? { env } : {}) });
    void ctx.sessions.fireHook("ConfigChange", { source: "mcp", reason: "server added: " + name });
    return sendParsed(reply, McpListResponseSchema.shape.servers.element, server, 201);
  });

  app.delete("/api/mcp/:name", async (request, reply) => {
    const { name } = parseParams(NameParams, request.params);
    const removed = await ctx.mcp.remove(name);
    if (!removed) throw notFound(`Unknown MCP server: ${name}`);
    await ctx.vault.delete("mcp-token-" + name);
    void ctx.sessions.fireHook("ConfigChange", { source: "mcp", reason: "server removed: " + name });
    return sendParsed(reply, OkResponseSchema, { ok: true });
  });

  app.post("/api/mcp/:name/restart", async (request, reply) => {
    const { name } = parseParams(NameParams, request.params);
    const server = await ctx.mcp.restart(name);
    void ctx.sessions.fireHook("ConfigChange", { source: "mcp", reason: "server restarted: " + name });
    return sendParsed(reply, McpRestartResponseSchema, { status: server.status });
  });
}
