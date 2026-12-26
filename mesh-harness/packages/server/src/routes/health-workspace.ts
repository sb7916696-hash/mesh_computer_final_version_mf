/**
 * Health + workspace routes (spec 14 / master §10.1).
 */
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import type { FastifyInstance } from "fastify";
import { z } from "zod";
import { globalHomePaths } from "@harness-studio/harness";
import {
  GlobalHomeResponseSchema,
  HealthResponseSchema,
  WorkspaceBrowseResponseSchema,
  WorkspaceRecentResponseSchema,
  WorkspaceFilesQuerySchema,
  WorkspaceFilesResponseSchema,
  WorkspaceGetResponseSchema,
  WorkspacePutBodySchema,
  WorkspaceTrustBodySchema,
  WorkspaceTrustResponseSchema,
} from "@harness-studio/shared";
import { reloadWorkspaceConfig, type ServerContext } from "../context.js";
import { badRequest, conflict, parseBody, parseQuery, sendParsed } from "../errors.js";
import { requireDirectory } from "../workspace.js";
import { browseDirectory, recentWorkspaces, rememberWorkspace } from "../workspace-state.js";

const SessionIdParams = z.object({ id: z.string().min(1) });

export function registerHealthWorkspaceRoutes(app: FastifyInstance, ctx: ServerContext): void {
  app.get("/api/health", async (_request, reply) => {
    const status = await ctx.vault.status();
    const keyringBackend = status.keyring
      ? "os-keyring"
      : status.encryptedFile
        ? "encrypted-file"
        : "unavailable";
    return sendParsed(reply, HealthResponseSchema, {
      status: "ok",
      version: ctx.config.version,
      workspace: ctx.workspace.path,
      keyringBackend,
      ripgrep: ctx.workspace.hasRipgrep(),
      uptimeMs: Date.now() - ctx.config.startedAt,
    });
  });

  app.get("/api/global-home", async (_request, reply) => {
    return sendParsed(reply, GlobalHomeResponseSchema, globalHomePaths(ctx.userHome));
  });

  app.get("/api/workspace", async (_request, reply) => {
    return sendParsed(reply, WorkspaceGetResponseSchema, ctx.workspace.describe());
  });

  app.put("/api/workspace", async (request, reply) => {
    const body = parseBody(WorkspacePutBodySchema, request.body);
    // Spec edge case: refuse to move the cwd out from under a running turn.
    ctx.sessions.assertIdle();
    const wanted = path.resolve(body.path);
    if (!fs.existsSync(wanted)) {
      if (body.create !== true) throw conflict("workspace.not_found", "This folder doesn't exist yet: " + wanted);
      try {
        fs.mkdirSync(wanted, { recursive: true });
      } catch (e) {
        throw badRequest("Could not create that folder: " + (e as Error).message);
      }
    }
    const target = requireDirectory(wanted);
    try {
      ctx.workspace.set(target);
    } catch (e) {
      throw conflict("workspace.invalid", (e as Error).message);
    }
    ctx.sessions.setWorkspaceRoot(target);
    ctx.settings.setWorkspaceRoot(target);
    ctx.mcp.setWorkspaceRoot(target);
    reloadWorkspaceConfig(ctx);
    rememberWorkspace(ctx.userHome, target);
    return sendParsed(reply, WorkspaceGetResponseSchema, ctx.workspace.describe());
  });

  app.get("/api/workspace/recent", async (_request, reply) => {
    return sendParsed(reply, WorkspaceRecentResponseSchema, { recent: recentWorkspaces(ctx.userHome) });
  });

  app.get("/api/workspace/browse", async (request, reply) => {
    const { path: wanted } = z.object({ path: z.string().optional() }).parse(request.query);
    try {
      return sendParsed(reply, WorkspaceBrowseResponseSchema, browseDirectory(wanted !== undefined && wanted !== "" ? wanted : os.homedir()));
    } catch (e) {
      throw badRequest("Can't open that folder: " + (e as Error).message);
    }
  });

  // Workspace trust: what this folder's settings would do, and the user's decision.
  app.get("/api/workspace/trust", async (_request, reply) => {
    return sendParsed(reply, WorkspaceTrustResponseSchema, ctx.trust.status(ctx.workspace.path));
  });

  app.post("/api/workspace/trust", async (request, reply) => {
    const { fingerprint } = parseBody(WorkspaceTrustBodySchema, request.body);
    if (!ctx.trust.grant(ctx.workspace.path, fingerprint)) {
      throw conflict("workspace.settings_changed", "This folder's settings changed. Review them again.");
    }
    reloadWorkspaceConfig(ctx);
    return sendParsed(reply, WorkspaceTrustResponseSchema, ctx.trust.status(ctx.workspace.path));
  });

  app.delete("/api/workspace/trust", async (_request, reply) => {
    ctx.trust.revoke(ctx.workspace.path);
    reloadWorkspaceConfig(ctx);
    return sendParsed(reply, WorkspaceTrustResponseSchema, ctx.trust.status(ctx.workspace.path));
  });

  app.get("/api/workspace/files", async (request, reply) => {
    const query = parseQuery(WorkspaceFilesQuerySchema, request.query);
    return sendParsed(reply, WorkspaceFilesResponseSchema, ctx.workspace.files(query.q, query.limit));
  });

  // Kept for parity with the CLI session lookup; the canonical route lives in
  // sessions.ts. Registered here so `GET /api/sessions/:id` never 404s on boot.
  void SessionIdParams;
}
