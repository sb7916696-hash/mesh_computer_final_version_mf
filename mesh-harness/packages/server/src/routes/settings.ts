/**
 * Settings routes (spec 14 / master §10.1): `GET|PUT /api/settings`.
 *
 * The merged view (user → project) is the default; `?scope=user|project`
 * targets one file. Writes merge one level deep so a partial UI save cannot
 * erase sibling keys it did not send.
 */
import type { FastifyInstance } from "fastify";
import { z } from "zod";
import {
  SettingsResponseSchema,
  SettingsUpdateBodySchema,
} from "@harness-studio/shared";
import type { ServerContext } from "../context.js";
import { parseBody, parseQuery, sendParsed } from "../errors.js";
import { loadCustomProfiles } from "../context.js";

const SettingsQuerySchema = z.object({
  scope: z.enum(["user", "project"]).optional(),
});

export function registerSettingsRoutes(app: FastifyInstance, ctx: ServerContext): void {
  app.get("/api/settings", async (request, reply) => {
    const query = parseQuery(SettingsQuerySchema, request.query);
    return sendParsed(reply, SettingsResponseSchema, {
      settings: ctx.settings.read(query.scope),
    });
  });

  app.put("/api/settings", async (request, reply) => {
    const query = parseQuery(SettingsQuerySchema, request.query);
    const body = parseBody(SettingsUpdateBodySchema, request.body);
    const scope = query.scope ?? "project";
    const settings = scope === "project"
      ? ctx.trust.editByUser(ctx.workspace.path, () => ctx.settings.write(scope, body.settings))
      : ctx.settings.write(scope, body.settings);
    // Custom OpenAI-compatible profiles are read from settings on every
    // catalog build; live sessions must pick up the new set immediately.
    ctx.sessions.setCustomProviders(loadCustomProfiles(ctx.settings));
    void ctx.sessions.fireHook("ConfigChange", {
      source: "settings",
      reason: scope + " settings saved",
    });
    return sendParsed(reply, SettingsResponseSchema, { settings });
  });
}
