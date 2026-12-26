/**
 * SSE stream (spec 14 / master §10.2): `GET /api/sessions/:id/events`.
 *
 * Hijacks the reply because Fastify's content-type negotiation has no notion
 * of an endless `text/event-stream` body. The hub owns replay, resync and the
 * snapshot-then-live handshake; this module only frames bytes on the socket.
 */
import type { FastifyInstance } from "fastify";
import { z } from "zod";
import { SessionEventsQuerySchema } from "@harness-studio/shared";
import type { ServerContext } from "../context.js";
import { parseParams, parseQuery } from "../errors.js";
import type { SseSink } from "../hub/hub.js";

const IdParams = z.object({ id: z.string().min(1) });

export function registerEventRoutes(app: FastifyInstance, ctx: ServerContext): void {
  app.get("/api/sessions/:id/events", async (request, reply) => {
    const { id } = parseParams(IdParams, request.params);
    const query = parseQuery(SessionEventsQuerySchema, request.query);
    // Hydrates the runtime so the snapshot reflects persisted state (404 here).
    const runtime = ctx.sessions.require(id);

    const header = request.headers["last-event-id"];
    const parsedHeader = typeof header === "string" ? Number.parseInt(header, 10) : Number.NaN;
    const lastEventId = Number.isFinite(parsedHeader) ? parsedHeader : query.lastEventId;

    const headers: Record<string, string> = {
      "Content-Type": "text/event-stream; charset=utf-8",
      "Cache-Control": "no-cache, no-transform",
      Connection: "keep-alive",
      "X-Accel-Buffering": "no",
    };
    // `reply.hijack()` bypasses Fastify's hooks, so CORS is echoed here.
    const origin = request.headers.origin;
    if (origin !== undefined) {
      headers["Access-Control-Allow-Origin"] = origin;
      headers["Vary"] = "Origin";
    }

    reply.hijack();
    reply.raw.writeHead(200, headers);
    reply.raw.write("retry: 3000\n\n");

    const sink: SseSink = {
      send(event: string, data: unknown, eventId: number): void {
        if (reply.raw.writableEnded || reply.raw.destroyed) return;
        reply.raw.write(`id: ${eventId}\nevent: ${event}\ndata: ${JSON.stringify(data)}\n\n`);
      },
    };

    const detach = await ctx.hub.attach(id, sink, {
      ...(lastEventId !== undefined ? { lastEventId } : {}),
      snapshot: () => runtime.snapshot(),
    });

    let closed = false;
    const close = (): void => {
      if (closed) return;
      closed = true;
      detach();
    };
    request.raw.on("close", close);
    request.raw.on("error", close);
  });
}
