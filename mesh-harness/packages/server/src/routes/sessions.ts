/**
 * Session routes (spec 14 / master §10.1): list, create, hydrate, patch,
 * delete, fork, submit, abort, compact, revert.
 */
import type { FastifyInstance } from "fastify";
import { z } from "zod";
import {
  OkResponseSchema,
  PermissionResolutionBodySchema,
  PermissionResolutionResponseSchema,
  QuestionResolutionBodySchema,
  QuestionResolutionResponseSchema,
  SessionAbortResponseSchema,
  SessionBackgroundResponseSchema,
  SessionSendNowResponseSchema,
  SessionCompactBodySchema,
  SessionCompactResponseSchema,
  SessionCreateBodySchema,
  SessionCreateResponseSchema,
  SessionDetailResponseSchema,
  SessionForkBodySchema,
  SessionForkResponseSchema,
  SessionListResponseSchema,
  SessionMessagesBodySchema,
  SessionMessagesResponseSchema,
  SessionPatchBodySchema,
  SessionRevertBodySchema,
  SessionRevertResponseSchema,
  SessionUploadBodySchema,
  SessionUploadResponseSchema,
} from "@harness-studio/shared";
import { ensureWorktree } from "@harness-studio/harness";
import type { ServerContext } from "../context.js";
import { badRequest, conflict, notFound, parseBody, parseParams, parseQuery, sendParsed } from "../errors.js";
import { MAX_UPLOAD_BYTES, removeUpload, storeUpload } from "../uploads.js";
import { requireDirectory } from "../workspace.js";

const IdParams = z.object({ id: z.string().min(1) });
const RequestIdParams = z.object({ requestId: z.string().min(1) });
const QuestionIdParams = z.object({ questionId: z.string().min(1) });

export function registerSessionRoutes(app: FastifyInstance, ctx: ServerContext): void {
  app.get("/api/sessions", async (request, reply) => {
    const query = request.query as { workspace?: string } | undefined;
    const workspace = typeof query?.workspace === "string" ? query.workspace : ctx.workspace.path;
    return sendParsed(reply, SessionListResponseSchema, {
      sessions: ctx.sessions.list(workspace),
    });
  });

  app.post("/api/sessions", async (request, reply) => {
    const body = parseBody(SessionCreateBodySchema, request.body);
    let workspacePath = requireDirectory(body.workspacePath);
    if (body.worktree !== undefined) {
      try {
        workspacePath = ensureWorktree(workspacePath, body.worktree);
      } catch (e) {
        throw badRequest((e as Error).message);
      }
      void ctx.sessions.fireHook("WorktreeCreate", {
        worktree: body.worktree,
        reason: workspacePath,
      });
    }
    const row = ctx.sessions.create({
      workspacePath,
      ...(body.title !== undefined ? { title: body.title } : {}),
      ...(body.mode !== undefined ? { mode: body.mode } : {}),
      ...(body.providerId !== undefined ? { providerId: body.providerId } : {}),
      ...(body.modelId !== undefined ? { modelId: body.modelId } : {}),
      ...(body.agentName !== undefined ? { agentName: body.agentName } : {}),
    });
    return sendParsed(reply, SessionCreateResponseSchema, {
      id: row.id,
      title: row.title ?? null,
      mode: row.mode ?? "default",
      providerId: row.provider_id ?? null,
      modelId: row.model_id ?? null,
      createdAt: row.created_at,
    }, 201);
  });

  app.get("/api/sessions/:id", async (request, reply) => {
    const { id } = parseParams(IdParams, request.params);
    const runtime = ctx.sessions.require(id);
    return sendParsed(reply, SessionDetailResponseSchema, runtime.full());
  });

  app.patch("/api/sessions/:id", async (request, reply) => {
    const { id } = parseParams(IdParams, request.params);
    const patch = parseBody(SessionPatchBodySchema, request.body);
    const runtime = ctx.sessions.require(id);

    if (patch.title !== undefined) runtime.setTitle(patch.title);
    if (patch.mode !== undefined) runtime.setMode(patch.mode);
    if (patch.providerId !== undefined) runtime.setProviderAndModel(patch.providerId, patch.modelId);
    else if (patch.modelId !== undefined) {
      runtime.setProviderAndModel(runtime.row().provider_id ?? "anthropic", patch.modelId);
    }
    if (patch.agentName !== undefined) runtime.setAgent(patch.agentName.length === 0 ? null : patch.agentName);

    return sendParsed(reply, OkResponseSchema, { ok: true });
  });

  app.delete("/api/sessions/:id", async (request, reply) => {
    const { id } = parseParams(IdParams, request.params);
    const removed = await ctx.sessions.delete(id);
    if (!removed) throw notFound(`Unknown session: ${id}`);
    return sendParsed(reply, OkResponseSchema, { ok: true });
  });

  app.post("/api/sessions/:id/fork", async (request, reply) => {
    const { id } = parseParams(IdParams, request.params);
    const body = parseBody(SessionForkBodySchema, request.body);
    const row = ctx.sessions.fork(id, body.fromMessageId);
    return sendParsed(reply, SessionForkResponseSchema, { id: row.id }, 201);
  });

  app.delete("/api/sessions/:id/queue/:queuedId", async (request, reply) => {
    const { id, queuedId } = parseParams(z.object({ id: z.string().min(1), queuedId: z.string().min(1) }), request.params);
    if (!ctx.sessions.require(id).cancelQueued(queuedId)) {
      throw notFound("That message was already read, or there is no such message.");
    }
    return sendParsed(reply, OkResponseSchema, { ok: true });
  });

  app.post("/api/sessions/:id/messages", async (request, reply) => {
    const { id } = parseParams(IdParams, request.params);
    const body = parseBody(SessionMessagesBodySchema, request.body);
    const runtime = ctx.sessions.require(id);
    const { turnId, queued } = await runtime.submit({
      content: body.content,
      ...(body.attachments !== undefined ? { attachments: body.attachments } : {}),
      ...(body.modeOverride !== undefined ? { modeOverride: body.modeOverride } : {}),
    });
    return sendParsed(reply, SessionMessagesResponseSchema, { turnId, ...(queued === true ? { queued } : {}) }, 202);
  });

  /**
   * Copies one file from the user's computer into the session upload folder.
   * The body is raw bytes (`application/octet-stream`) so a 25 MiB file does
   * not need base64 or multipart parsing; the display name travels in `?name=`.
   */
  app.post(
    "/api/sessions/:id/uploads",
    { bodyLimit: MAX_UPLOAD_BYTES },
    async (request, reply) => {
      const { id } = parseParams(IdParams, request.params);
      const query = parseQuery(SessionUploadBodySchema, request.query);
      const runtime = ctx.sessions.require(id);
      const data = request.body;
      if (!Buffer.isBuffer(data)) throw badRequest("Upload body must be raw bytes");
      if (data.length === 0) throw badRequest("Upload is empty");
      if (data.length > MAX_UPLOAD_BYTES) {
        throw badRequest("Upload is larger than " + Math.round(MAX_UPLOAD_BYTES / (1024 * 1024)) + " MiB");
      }
      const stored = await storeUpload({
        workspaceRoot: runtime.workspaceRoot,
        sessionId: id,
        name: query.name,
        data,
        ...(query.type !== undefined ? { type: query.type } : {}),
      });
      return sendParsed(reply, SessionUploadResponseSchema, stored, 201);
    },
  );

  app.delete("/api/sessions/:id/uploads/:name", async (request, reply) => {
    const params = parseParams(
      z.object({ id: z.string().min(1), name: z.string().min(1) }),
      request.params,
    );
    const runtime = ctx.sessions.require(params.id);
    const removed = await removeUpload(runtime.workspaceRoot, params.id, params.name);
    return sendParsed(reply, OkResponseSchema, { ok: removed });
  });

  app.post("/api/sessions/:id/background", async (request, reply) => {
    const { id } = parseParams(IdParams, request.params);
    return sendParsed(reply, SessionBackgroundResponseSchema, { moved: ctx.sessions.require(id).moveToBackground() });
  });

  app.post("/api/sessions/:id/send-now", async (request, reply) => {
    const { id } = parseParams(IdParams, request.params);
    return sendParsed(reply, SessionSendNowResponseSchema, ctx.sessions.require(id).sendNow());
  });

  app.post("/api/sessions/:id/abort", async (request, reply) => {
    const { id } = parseParams(IdParams, request.params);
    const runtime = ctx.sessions.require(id);
    return sendParsed(reply, SessionAbortResponseSchema, { aborted: runtime.abort() });
  });

  app.post("/api/sessions/:id/compact", async (request, reply) => {
    const { id } = parseParams(IdParams, request.params);
    const body = parseBody(SessionCompactBodySchema, request.body);
    const runtime = ctx.sessions.require(id);
    if (runtime.isBusy) throw conflict("turn.busy", "Cannot compact while a turn is running");
    const result = await runtime.compact(body.focusInstructions);
    return sendParsed(reply, SessionCompactResponseSchema, result);
  });

  app.post("/api/sessions/:id/revert", async (request, reply) => {
    const { id } = parseParams(IdParams, request.params);
    const body = parseBody(SessionRevertBodySchema, request.body);
    const runtime = ctx.sessions.require(id);
    if (runtime.isBusy) throw conflict("turn.busy", "Cannot revert while a turn is running");
    const result = runtime.revert(body.checkpointId);
    return sendParsed(reply, SessionRevertResponseSchema, {
      restored: result.restored,
      deleted: result.deleted,
    });
  });

  // Approval / question ids do not carry a session id; the manager resolves
  // whichever live runtime owns the suspension.
  app.post("/api/permissions/:requestId", async (request, reply) => {
    const { requestId } = parseParams(RequestIdParams, request.params);
    const body = parseBody(PermissionResolutionBodySchema, request.body);
    const runtime = ctx.sessions.findByApprovalId(requestId);
    if (runtime === null) throw notFound(`Unknown permission request: ${requestId}`);
    const resolved = runtime.resolvePermission(
      requestId,
      body.decision,
      body.updatedInput,
      body.feedback,
    );
    return sendParsed(reply, PermissionResolutionResponseSchema, { resolved });
  });

  app.post("/api/questions/:questionId", async (request, reply) => {
    const { questionId } = parseParams(QuestionIdParams, request.params);
    const body = parseBody(QuestionResolutionBodySchema, request.body);
    const runtime = ctx.sessions.findByApprovalId(questionId);
    if (runtime === null) throw notFound(`Unknown question or plan: ${questionId}`);
    const resolved = runtime.resolveQuestion(
      questionId,
      body.answers,
      body.approved,
      body.editedPlan,
      body.nextMode,
    );
    return sendParsed(reply, QuestionResolutionResponseSchema, { resolved });
  });
}
