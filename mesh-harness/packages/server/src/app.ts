/**
 * Fastify application factory (spec 14 / master §10). Order matters:
 *
 * 1. `@fastify/cors` — loopback dev servers live on a different port.
 * 2. `AuthGuard` as an `onRequest` hook — Host/Origin verification plus the
 *    optional bearer token, before any body is parsed.
 * 3. Routes, then the error renderer and the 404 handler.
 * 4. `onClose` teardown so SIGINT never leaves a child MCP process or an open
 *    SQLite handle behind.
 */
import Fastify, { type FastifyInstance, type FastifyServerOptions } from "fastify";
import cors from "@fastify/cors";
import { shutdownBackgroundShells } from "@harness-studio/harness";
import { ApiError, type ApiErrorBody } from "./errors.js";
import { createContext, type ContextOptions, type ServerContext } from "./context.js";
import { registerRoutes } from "./routes/index.js";
import { AuthGuard, isLoopbackAddress } from "./middleware/auth.js";
import { registerStaticUi } from "./static.js";
import { MAX_UPLOAD_BYTES } from "./uploads.js";
import { globalRedactor } from "./vault/redactor.js";

export interface BuildAppOptions extends ContextOptions {
  /** Extra allowed request origins (Vite dev server, packaged UI). */
  allowedOrigins?: string[];
  /** Built UI directory to serve at `/` (Phase 9 one-command launcher). */
  uiDir?: string;
  logger?: boolean;
  fastify?: FastifyServerOptions;
}

export interface BuiltApp {
  app: FastifyInstance;
  ctx: ServerContext;
}

const FATAL_BODY_CODES = new Set([
  "FST_ERR_CTP_INVALID_JSON_BODY",
  "FST_ERR_CTP_EMPTY_JSON_BODY",
  "FST_ERR_CTP_INVALID_MEDIA_TYPE",
  "FST_ERR_CTP_BODY_TOO_LARGE",
]);

export function buildApp(opts: BuildAppOptions): BuiltApp {
  const app = Fastify({
    logger: opts.logger ?? false,
    bodyLimit: 8 * 1024 * 1024,
    ...opts.fastify,
  });

  const base = createContext(opts);
  const ctx: ServerContext = { ...base, app };

  // Composer uploads are raw bytes, not JSON or multipart. The route itself
  // narrows the limit to MAX_UPLOAD_BYTES; this parser must allow that much.
  app.addContentTypeParser(
    "application/octet-stream",
    { parseAs: "buffer", bodyLimit: MAX_UPLOAD_BYTES },
    (_request, body, done) => done(null, body),
  );

  void app.register(cors, {
    origin: true,
    methods: ["GET", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"],
    allowedHeaders: ["Content-Type", "Authorization", "Last-Event-ID"],
    exposedHeaders: [],
    maxAge: 600,
  });

  const guard = new AuthGuard({
    ...(opts.authToken !== undefined ? { token: opts.authToken } : {}),
    ...(opts.allowedOrigins !== undefined ? { allowedOrigins: opts.allowedOrigins } : {}),
    loopbackOnly: isLoopbackAddress(opts.host),
  });
  app.addHook("onRequest", guard.hook);

  registerRoutes(app, ctx);

  // Phase 9: serve the built UI from the same origin. API routes were
  // registered first, so their exact paths still win over this wildcard.
  if (opts.uiDir !== undefined) {
    registerStaticUi(app, { root: opts.uiDir });
  }

  app.setErrorHandler((error: unknown, request, reply) => {
    if (error instanceof ApiError) {
      if (error.statusCode === 401) {
        void reply.header(
          "WWW-Authenticate",
          'Bearer realm="the-vel", error="invalid_token"',
        );
      }
      if (error.statusCode >= 500) {
        ctx.log("error", `${request.method} ${request.url} → ${error.code}: ${error.message}`);
      }
      // Spec 15 §S3: error bodies are redacted too — a provider 4xx often
      // echoes back the header/body it rejected.
      return reply.code(error.statusCode).send(globalRedactor.redactObject(error.body()));
    }

    const fastifyError = error as { code?: string; statusCode?: number; message?: string };
    const code = fastifyError.code ?? "";
    if (FATAL_BODY_CODES.has(code)) {
      const status = code === "FST_ERR_CTP_BODY_TOO_LARGE" ? 413 : 400;
      const body: ApiErrorBody = {
        error: {
          code: "request.invalid",
          message: status === 413 ? "Request body is too large" : "Malformed request body",
        },
      };
      return reply.code(status).send(body);
    }
    // Never leak stack traces, file paths or secret-bearing messages.
    const message = fastifyError.message ?? "Unknown error";
    ctx.log("error", `${request.method} ${request.url} failed: ${message}`);
    const body: ApiErrorBody = { error: { code: "internal.error", message: "Internal server error" } };
    return reply.code(500).send(body);
  });

  app.setNotFoundHandler((request, reply) => {
    const body: ApiErrorBody = {
      error: { code: "not_found", message: `No route for ${request.method} ${request.url}` },
    };
    return reply.code(404).send(body);
  });

  app.addHook("onClose", async () => {
    ctx.scheduler.stop();
    ctx.terminals.shutdown();
    await shutdownBackgroundShells();
    try {
      await ctx.browser.close();
    } catch (e) {
      ctx.log("error", `browser close failed: ${(e as Error).message}`);
    }
    try {
      await ctx.sessions.shutdown();
    } catch (e) {
      ctx.log("error", `session shutdown failed: ${(e as Error).message}`);
    }
    try {
      await ctx.mcp.shutdown();
    } catch (e) {
      ctx.log("error", `mcp shutdown failed: ${(e as Error).message}`);
    }
    ctx.hub.shutdown();
    try {
      ctx.store.close();
    } catch (e) {
      ctx.log("error", `store close failed: ${(e as Error).message}`);
    }
  });

  return { app, ctx };
}
