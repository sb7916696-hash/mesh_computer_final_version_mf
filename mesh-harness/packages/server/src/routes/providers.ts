/**
 * Provider routes (spec 13/14): list providers with key hints and model
 * capabilities, live connection test, and custom OpenAI-compatible profiles.
 *
 * Raw secrets never leave the vault: `keyHint` is the masked hint produced by
 * the storage backend at write time.
 */
import fs from "node:fs";
import type { FastifyInstance } from "fastify";
import { z } from "zod";
import {
  OkResponseSchema,
  ProviderAddBodySchema,
  ProviderCustomBodySchema,
  ProviderCustomResponseSchema,
  ProviderDirectoryResponseSchema,
  ProviderListResponseSchema,
  ProviderTestBodySchema,
  ProviderTestResponseSchema,
} from "@harness-studio/shared";
import {
  OpenAICompatAdapter,
  PROVIDER_DIRECTORY,
  catalogForProvider,
  urlPlaceholders,
  type ModelInfo,
  type ProviderAdapter,
  type ProviderId,
} from "@harness-studio/providers";
import type { ServerContext } from "../context.js";
import { loadCustomProfiles } from "../context.js";
import { badRequest, conflict, notFound, parseBody, parseParams, sendParsed } from "../errors.js";
import { isRecord } from "../settings.js";

const ProviderParams = z.object({ id: z.string().min(1) });

/** Providers that can run without a stored credential. */
const KEYLESS = new Set(["ollama"]);

/** A key must not travel in the clear beyond this machine or the local network. */
export function isSafeProviderUrl(raw: string): boolean {
  const url = new URL(raw);
  if (url.protocol === "https:") return true;
  if (url.protocol !== "http:") return false;
  // Whole addresses only: 10.example.com is a public name, not a private address.
  return /^(localhost|\[::1\]|127\.\d+\.\d+\.\d+|10\.\d+\.\d+\.\d+|192\.168\.\d+\.\d+|172\.(1[6-9]|2\d|3[01])\.\d+\.\d+|[a-z0-9-]+\.local)$/i.test(url.hostname);
}

interface TestResult {
  ok: boolean;
  error?: string;
  at: number;
}

const testResults = new Map<string, TestResult>();

/** A changed key invalidates what we learned with the old one. */
export function invalidateProviderState(keyId: string): void {
  if (!keyId.startsWith("provider:")) return;
  const id = keyId.slice("provider:".length);
  testResults.delete(id);
  liveCache.delete("native:" + id);
  liveCache.delete("custom:" + id);
}

export function registerProviderRoutes(app: FastifyInstance, ctx: ServerContext): void {
  app.get("/api/providers", async (_request, reply) => {
    const entries = await ctx.vault.list();
    const hintFor = (keyId: string): string | null =>
      entries.find((e) => e.keyId === keyId)?.hint ?? null;

    const providers: Array<{
      id: string;
      displayName: string;
      status: "connected" | "error" | "unconfigured";
      keyHint: string | null;
      models: Array<{
        id: string;
        displayName?: string;
        contextWindow: number;
        maxOutputTokens: number;
        supportsVision: boolean;
        supportsTools: boolean;
        supportsThinking: boolean;
        inputCostPerMTok?: number;
        outputCostPerMTok?: number;
      }>;
    }> = [];

    const auth = ctx.vault.authContext();

    const nativeRows = await Promise.all(ctx.registry.list().map(async (adapter) => {
      const keyId = "provider:" + adapter.id;
      const hint = hintFor(keyId);
      const last = testResults.get(adapter.id);
      const configured = KEYLESS.has(adapter.id) || hint !== null;
      const status: "connected" | "error" | "unconfigured" = last !== undefined && !last.ok
        ? "error"
        : configured
          ? "connected"
          : "unconfigured";
      const catalogModels = catalogForProvider(adapter.id, ctx.catalog);
      // configured providers get their live list when one is reachable
      const models = configured
        ? await discoverModels("native:" + adapter.id, adapter, auth, catalogModels)
        : catalogModels;
      return {
        id: String(adapter.id),
        displayName: adapter.displayName,
        status,
        keyHint: hint,
        models: models.map(toModelView),
      };
    }));

    const customs = loadCustomProfiles(ctx.settings);
    const customRows = await Promise.all(Object.entries(customs).map(async ([id, profile]) => {
      const keyRef = profile.apiKeyRef ?? "provider:" + id;
      const hint = hintFor(keyRef);
      const last = testResults.get(id);
      const adapter = new OpenAICompatAdapter({ profile });
      const listed: ModelInfo[] = (profile.modelIds ?? []).map((modelId) => ({
        provider: "openai-compat",
        id: modelId,
        displayName: modelId,
        contextWindow: profile.contextWindow ?? 128_000,
        maxOutputTokens: profile.maxOutputTokens ?? 0,
        supportsVision: profile.supportsVision ?? false,
        supportsTools: profile.supportsTools ?? true,
        supportsThinking: profile.supportsThinking ?? false,
        source: "config",
      }));
      const placeholder: ModelInfo = {
        provider: "openai-compat",
        id: profile.name + "/*",
        displayName: profile.displayName ?? profile.name,
        contextWindow: profile.contextWindow ?? 0,
        maxOutputTokens: profile.maxOutputTokens ?? 0,
        supportsVision: profile.supportsVision ?? false,
        supportsTools: profile.supportsTools ?? true,
        supportsThinking: profile.supportsThinking ?? false,
        source: "config",
      };
      const fallback = listed.length > 0 ? listed : [placeholder];
      // key present (or keyless local endpoint) → import the real catalog
      const isLocal = /^https?:\/\/(127\.0\.0\.1|localhost|\[::1\])/i.test(profile.baseUrl);
      const models = hint !== null || isLocal
        ? await discoverModels("custom:" + id, adapter, auth, fallback)
        : fallback;
      return {
        id,
        displayName: profile.displayName ?? id,
        status: (last !== undefined && !last.ok ? "error" : hint !== null || isLocal ? "connected" : "unconfigured") as
          | "connected"
          | "error"
          | "unconfigured",
        keyHint: hint,
        models: models.map(toModelView),
      };
    }));

    providers.push(...nativeRows, ...customRows);
    providers.sort((a, b) => a.id.localeCompare(b.id));
    return sendParsed(reply, ProviderListResponseSchema, { providers });
  });

  app.post("/api/providers/:id/test", async (request, reply) => {
    const { id } = parseParams(ProviderParams, request.params);
    parseBody(ProviderTestBodySchema, request.body);
    const auth = ctx.vault.authContext();

    const custom = loadCustomProfiles(ctx.settings)[id];
    let adapter: ProviderAdapter | null = null;
    if (custom !== undefined) {
      adapter = new OpenAICompatAdapter({ profile: custom });
    } else {
      adapter = ctx.registry.get(id as ProviderId) ?? null;
    }
    if (adapter === null) throw notFound(`Unknown provider: ${id}`);

    const result = await adapter.testConnection(auth);
    testResults.set(id, {
      ok: result.ok,
      ...(result.error !== undefined ? { error: result.error } : {}),
      at: Date.now(),
    });
    return sendParsed(reply, ProviderTestResponseSchema, {
      ok: result.ok,
      latencyMs: result.latencyMs,
      ...(result.error !== undefined ? { error: result.error } : {}),
    });
  });

  app.get("/api/providers/directory", async (_request, reply) => {
    const added = new Set([...ctx.registry.list().map((a) => String(a.id)), ...Object.keys(loadCustomProfiles(ctx.settings))]);
    return sendParsed(reply, ProviderDirectoryResponseSchema, {
      providers: PROVIDER_DIRECTORY.map((p) => ({ ...p, placeholders: urlPlaceholders(p.baseUrl), added: added.has(p.id) })),
    });
  });

  // For the user, in every folder: unlike a project's list, it needs no folder trust.
  app.post("/api/providers", async (request, reply) => {
    const body = parseBody(ProviderAddBodySchema, request.body);
    if (ctx.registry.get(body.id as ProviderId) !== undefined) {
      throw conflict("provider.exists", body.displayName + " is already built in. Add its key above.");
    }
    if (!isSafeProviderUrl(body.baseUrl)) {
      throw badRequest("Use an https:// address. Plain http would send your key unencrypted; it is only allowed on this machine or your local network.");
    }
    ctx.settings.write("user", {
      customProviders: {
        [body.id]: {
          displayName: body.displayName,
          baseUrl: body.baseUrl.replace(/\/+$/, ""),
          apiKeyEnv: "provider:" + body.id,
          ...(body.modelIds !== undefined ? { modelIds: body.modelIds } : {}),
        },
      },
    });
    ctx.sessions.setCustomProviders(loadCustomProfiles(ctx.settings));
    invalidateProviderState("provider:" + body.id);
    return sendParsed(reply, ProviderCustomResponseSchema, { id: body.id, created: true }, 201);
  });

  app.delete("/api/providers/:id", async (request, reply) => {
    const { id } = parseParams(ProviderParams, request.params);
    const doc = ctx.settings.read("user");
    const current = isRecord(doc.customProviders) ? { ...doc.customProviders } : {};
    if (!(id in current)) throw notFound("Only providers you added can be removed: " + id);
    delete current[id];
    // Written whole: `write` merges, which would keep the entry being removed.
    fs.writeFileSync(ctx.settings.userPath(), JSON.stringify({ ...doc, customProviders: current }, null, 2) + "\n", "utf-8");
    await ctx.vault.delete("provider:" + id);
    ctx.sessions.setCustomProviders(loadCustomProfiles(ctx.settings));
    invalidateProviderState("provider:" + id);
    return sendParsed(reply, OkResponseSchema, { ok: true });
  });

  app.post("/api/providers/custom", async (request, reply) => {
    const body = parseBody(ProviderCustomBodySchema, request.body);
    const current = ctx.settings.read("user");
    const existed = isRecord(current.customProviders) && body.id in current.customProviders;

    const profile = {
      displayName: body.displayName,
      baseUrl: body.baseUrl,
      ...(body.apiKeyEnv !== undefined ? { apiKeyEnv: body.apiKeyEnv } : {}),
      ...(body.models !== undefined ? { models: body.models } : {}),
    };
    // Custom providers are user-scoped (global): the user's own key/endpoint,
    // so they must survive a folder switch and never depend on folder trust.
    ctx.settings.write("user", {
      customProviders: { [body.id]: profile },
    });
    ctx.sessions.setCustomProviders(loadCustomProfiles(ctx.settings));

    return sendParsed(reply, ProviderCustomResponseSchema, {
      id: body.id,
      created: !existed,
    }, existed ? 200 : 201);
  });
}

function toModelView(model: ModelInfo): {
  id: string;
  displayName?: string;
  contextWindow: number;
  maxOutputTokens: number;
  supportsVision: boolean;
  supportsTools: boolean;
  supportsThinking: boolean;
  inputCostPerMTok?: number;
  outputCostPerMTok?: number;
} {
  return {
    id: model.id,
    ...(model.displayName !== undefined && model.displayName !== model.id
      ? { displayName: model.displayName }
      : {}),
    contextWindow: model.contextWindow,
    maxOutputTokens: model.maxOutputTokens,
    supportsVision: model.supportsVision,
    supportsTools: model.supportsTools,
    supportsThinking: model.supportsThinking,
    ...(model.inputCostPerMTok !== undefined && model.inputCostPerMTok >= 0
      ? { inputCostPerMTok: model.inputCostPerMTok }
      : {}),
    ...(model.outputCostPerMTok !== undefined && model.outputCostPerMTok >= 0
      ? { outputCostPerMTok: model.outputCostPerMTok }
      : {}),
  };
}

/** Live `/models` discovery results, cached per provider (5 min). */
const LIVE_TTL_MS = 5 * 60_000;
const liveCache = new Map<string, { at: number; models: ModelInfo[] }>();

/**
 * Imports the provider's current model list. Falls back to the static catalog
 * (or the adapter's placeholder) when unreachable. Free models come back from
 * the adapters already labelled "… (free)".
 */
async function discoverModels(
  cacheKey: string,
  adapter: ProviderAdapter,
  auth: ReturnType<ServerContext["vault"]["authContext"]>,
  fallback: ModelInfo[],
): Promise<ModelInfo[]> {
  const cached = liveCache.get(cacheKey);
  if (cached !== undefined && Date.now() - cached.at < LIVE_TTL_MS) return cached.models;
  let models: ModelInfo[] = [];
  try {
    models = await adapter.listModels(auth);
  } catch {
    models = [];
  }
  // Only a real list is cached: a transient failure must not hide models for 5 minutes.
  // The adapter's "no list available" row isn't a list: keep the models the user named.
  if (models.length === 0 || models.every((m) => m.id.endsWith("/*"))) return fallback;
  liveCache.set(cacheKey, { at: Date.now(), models });
  return models;
}

