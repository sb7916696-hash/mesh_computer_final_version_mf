/**
 * Output styles, auto-memory, the status line and scheduled tasks.
 */
import type { FastifyInstance } from "fastify";
import { z } from "zod";
import {
  BackgroundProcessesResponseSchema,
  LspServersResponseSchema,
  MemoryResponseSchema,
  OkResponseSchema,
  OutputStylesResponseSchema,
  ScheduleCreateBodySchema,
  SchedulePatchBodySchema,
  ScheduleViewSchema,
  SchedulesResponseSchema,
  StatusLineResponseSchema,
} from "@harness-studio/shared";
import {
  autoMemoryFile,
  clearNotes,
  enabledPluginComponents,
  listBackgroundShells,
  listOutputStyles,
  LspManager,
  nextRunAfter,
  readNotes,
  runStatusLine,
  statusLineCommand,
  stopBackgroundShell,
} from "@harness-studio/harness";
import type { ServerContext } from "../context.js";
import { badRequest, notFound, parseBody, parseParams, parseQuery, sendParsed } from "../errors.js";
import { readJson } from "../settings.js";

const IdParams = z.object({ id: z.string().min(1) });

export function registerFeatureRoutes(app: FastifyInstance, ctx: ServerContext): void {
  const home = ctx.userHome;

  // The invocation ledger: every model call with its timing and tokens (NULL = not reported).
  app.get("/api/invocations", async (request, reply) => {
    const q = parseQuery(z.object({ sessionId: z.string().min(1).max(200).optional(), limit: z.coerce.number().int().min(1).max(5000).optional() }), request.query);
    return reply.send({ invocations: ctx.store.listInvocations({ ...(q.sessionId !== undefined ? { sessionId: q.sessionId } : {}), ...(q.limit !== undefined ? { limit: q.limit } : {}) }) });
  });

  // Task handoffs: what a model had done when the next one took over.
  app.get("/api/handoffs", async (request, reply) => {
    const q = parseQuery(z.object({ sessionId: z.string().min(1).max(200).optional() }), request.query);
    return reply.send({ handoffs: ctx.store.listHandoffs(q.sessionId) });
  });

  app.get("/api/processes", async (_request, reply) => {
    return sendParsed(reply, BackgroundProcessesResponseSchema, { processes: listBackgroundShells() });
  });

  app.post("/api/processes/:id/stop", async (request, reply) => {
    const { id } = parseParams(IdParams, request.params);
    if (!(await stopBackgroundShell(id))) throw notFound("Unknown process: " + id);
    return sendParsed(reply, OkResponseSchema, { ok: true });
  });

  app.get("/api/output-styles", async (_request, reply) => {
    const selected = readJson(ctx.settings.userPath()).outputStyle;
    return sendParsed(reply, OutputStylesResponseSchema, {
      styles: listOutputStyles(home).map(({ id, name, description }) => ({ id, name, description })),
      selected: typeof selected === "string" ? selected : "default",
    });
  });

  app.get("/api/memory", async (_request, reply) => {
    return sendParsed(reply, MemoryResponseSchema, {
      enabled: readJson(ctx.settings.userPath()).autoMemory !== false,
      notes: readNotes(ctx.workspace.path, home),
      file: autoMemoryFile(ctx.workspace.path, home),
    });
  });

  /** What the Lsp tool can reach here; starting a server still happens on use. */
  app.get("/api/lsp", async (_request, reply) => {
    const allowed = ctx.trust.isAllowed(ctx.workspace.path);
    const manager = new LspManager({
      workspaceRoot: ctx.workspace.path,
      home,
      allowed,
      pluginServers: enabledPluginComponents(home).lspServers,
    });
    try {
      return sendParsed(reply, LspServersResponseSchema, {
        servers: manager.status(),
        warnings: manager.warnings,
      });
    } finally {
      void manager.shutdown();
    }
  });

  app.delete("/api/memory", async (_request, reply) => {
    clearNotes(ctx.workspace.path, home);
    return sendParsed(reply, OkResponseSchema, { ok: true });
  });

  app.get("/api/sessions/:id/status-line", async (request, reply) => {
    const { id } = parseParams(IdParams, request.params);
    const command = statusLineCommand(home);
    if (command === null) return sendParsed(reply, StatusLineResponseSchema, { text: null });
    const row = ctx.store.getSession(id);
    if (row === undefined) throw notFound("Unknown session: " + id);
    const usage = ctx.store.sumUsage(id);
    const text = await runStatusLine(command, {
      session_id: id,
      cwd: row.workspace,
      model: { id: row.model_id ?? "", provider: row.provider_id ?? "" },
      usage: { input_tokens: usage.input_tokens, output_tokens: usage.output_tokens },
    });
    return sendParsed(reply, StatusLineResponseSchema, { text });
  });

  app.get("/api/schedules", async (_request, reply) => {
    return sendParsed(reply, SchedulesResponseSchema, { tasks: ctx.scheduler.store.list() });
  });

  app.post("/api/schedules", async (request, reply) => {
    const body = parseBody(ScheduleCreateBodySchema, request.body);
    try {
      nextRunAfter(body.schedule, new Date());
    } catch (e) {
      throw badRequest((e as Error).message);
    }
    const task = ctx.scheduler.store.add({
      name: body.name,
      prompt: body.prompt,
      schedule: body.schedule,
      workspace: ctx.workspace.path,
      providerId: body.providerId ?? null,
      modelId: body.modelId ?? null,
      mode: body.mode ?? "default",
    });
    return sendParsed(reply, ScheduleViewSchema, task, 201);
  });

  app.patch("/api/schedules/:id", async (request, reply) => {
    const { id } = parseParams(IdParams, request.params);
    const { enabled } = parseBody(SchedulePatchBodySchema, request.body);
    const current = ctx.scheduler.store.list().find((t) => t.id === id);
    if (current === undefined) throw notFound("Unknown scheduled task: " + id);
    // Turning one back on starts from now, rather than firing for the time it was off.
    const task = ctx.scheduler.store.update(id, { enabled, ...(enabled && !current.enabled ? { nextRunAt: nextRunAfter(current.schedule, new Date()).getTime() } : {}) });
    return sendParsed(reply, ScheduleViewSchema, task);
  });

  app.delete("/api/schedules/:id", async (request, reply) => {
    const { id } = parseParams(IdParams, request.params);
    if (!ctx.scheduler.store.remove(id)) throw notFound("Unknown scheduled task: " + id);
    return sendParsed(reply, OkResponseSchema, { ok: true });
  });

  app.post("/api/schedules/:id/run", async (request, reply) => {
    const { id } = parseParams(IdParams, request.params);
    const task = ctx.scheduler.store.list().find((t) => t.id === id);
    if (task === undefined) throw notFound("Unknown scheduled task: " + id);
    await ctx.scheduler.run(task);
    return sendParsed(reply, ScheduleViewSchema, ctx.scheduler.store.list().find((t) => t.id === id));
  });
}
