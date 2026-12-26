/**
 * Vault routes (spec 15 / master §10.1): masked listing, secret write, secret
 * delete. Responses never contain a raw secret, only the backend hint.
 */
import type { FastifyInstance } from "fastify";
import { z } from "zod";
import {
  OkResponseSchema,
  VaultKeyBodySchema,
  VaultListResponseSchema,
  VaultWriteResponseSchema,
} from "@harness-studio/shared";
import type { ServerContext } from "../context.js";
import { notFound, parseBody, parseParams, sendParsed, unavailable } from "../errors.js";
import { VaultUnavailableError } from "../vault/vault.js";
import { invalidateProviderState } from "./providers.js";

const KeyParams = z.object({ keyId: z.string().min(1) });

export function registerVaultRoutes(app: FastifyInstance, ctx: ServerContext): void {
  app.get("/api/vault/keys", async (_request, reply) => {
    const entries = await ctx.vault.list();
    return sendParsed(reply, VaultListResponseSchema, {
      keys: entries.map((entry) => ({
        keyId: entry.keyId,
        updatedAt: entry.updatedAt,
        hint: entry.hint,
        storageBackend: entry.storageBackend,
      })),
    });
  });

  app.post("/api/vault/keys", async (request, reply) => {
    const body = parseBody(VaultKeyBodySchema, request.body);
    try {
      const result = await ctx.vault.write(body.keyId, body.secret);
      invalidateProviderState(body.keyId);
      return sendParsed(reply, VaultWriteResponseSchema, {
        keyId: result.keyId,
        configured: true,
        hint: result.hint,
        storageBackend: result.storageBackend,
      }, 201);
    } catch (e) {
      if (e instanceof VaultUnavailableError) {
        throw unavailable("vault.unavailable", e.message);
      }
      throw e;
    }
  });

  app.delete("/api/vault/keys/:keyId", async (request, reply) => {
    const { keyId } = parseParams(KeyParams, request.params);
    const removed = await ctx.vault.delete(keyId);
    if (!removed) throw notFound(`Unknown vault key: ${keyId}`);
    invalidateProviderState(keyId);
    return sendParsed(reply, OkResponseSchema, { ok: true });
  });
}
