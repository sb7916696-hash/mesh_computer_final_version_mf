/**
 * openrouter adapter (public docs): OpenAI-shaped wire; dynamic model catalog
 * + pricing sync when a key is configured; static placeholder otherwise.
 */
import type {
  HarnessModelRequest,
  ModelInfo,
  ProviderAdapter,
  ProviderAuthContext,
  ProviderEvent,
} from "../types.js";
import { loadStaticCatalog } from "../registry.js";
import { expectOk, probeOpenAIStyle } from "../sse.js";
import { freeLabel, isFreePrice } from "../free-label.js";
import { streamOpenAIStyle } from "./openai-style.js";

const BASE = "https://openrouter.ai/api/v1";
const KEY_ID = "provider:openrouter";

function headers(key: string): Record<string, string> {
  return { authorization: `Bearer ${key}`, "x-title": "THE-VEL" };
}

export class OpenRouterAdapter implements ProviderAdapter {
  readonly id = "openrouter" as const;
  readonly displayName = "OpenRouter";
  readonly capabilities = { vision: true, thinking: true, tools: true, batch: false };

  async testConnection(ctx: ProviderAuthContext): Promise<{ ok: boolean; latencyMs: number; error?: string }> {
    const started = Date.now();
    try {
      const key = await ctx.getSecret(KEY_ID);
      if (!key) return { ok: false, latencyMs: 0, error: "no API key configured" };
      // `/models` is public and would pass with any key; `/key` checks this one.
      const res = await probeOpenAIStyle(`${BASE}/key`, headers(key));
      return { ok: res.ok, latencyMs: Date.now() - started, error: res.ok ? undefined : `HTTP ${res.status}` };
    } catch (err) {
      return { ok: false, latencyMs: Date.now() - started, error: String(err).slice(0, 200) };
    }
  }

  /**
   * Key configured → dynamic catalog (per-1M pricing derived from their
   * per-token pricing fields). No key → static placeholder (documented
   * decision: no key-less live probing).
   */
  async listModels(ctx: ProviderAuthContext): Promise<ModelInfo[]> {
    const key = await ctx.getSecret(KEY_ID);
    if (!key) return loadStaticCatalog().filter((m) => m.provider === this.id);
    try {
      const res = await fetch(`${BASE}/models`, { headers: headers(key), signal: AbortSignal.timeout(10_000) });
      await expectOk(res, "catalog sync failed");
      const body = (await res.json()) as {
        data?: Array<{
          id?: string;
          name?: string;
          context_length?: number;
          architecture?: { input_modalities?: string[] };
          pricing?: { prompt?: string; completion?: string };
          top_provider?: { max_completion_tokens?: number | null };
          supported_parameters?: string[];
        }>;
      };
      return (body.data ?? [])
        .filter((m): m is NonNullable<NonNullable<typeof body.data>[number]> & { id: string } =>
          typeof m.id === "string",
        )
        .map((m) => {
          const promptPrice = Number(m.pricing?.prompt);
          const completionPrice = Number(m.pricing?.completion);
          // OpenRouter uses negative prices for routers (billed at the routed
          // model's price); treat those as unknown instead of displaying them.
          const inputCostPerMTok =
            Number.isFinite(promptPrice) && promptPrice >= 0 ? promptPrice * 1_000_000 : undefined;
          const outputCostPerMTok =
            Number.isFinite(completionPrice) && completionPrice >= 0
              ? completionPrice * 1_000_000
              : undefined;
          const isFree = isFreePrice(inputCostPerMTok, outputCostPerMTok);
          const baseName = typeof m.name === "string" ? m.name : m.id;
          return {
            provider: this.id,
            id: m.id,
            displayName: isFree ? freeLabel(baseName) : baseName,
            contextWindow: m.context_length ?? 0,
            maxOutputTokens: m.top_provider?.max_completion_tokens ?? 16_000,
            supportsVision: (m.architecture?.input_modalities ?? []).includes("image"),
            // absent list = unknown: assume tools rather than hide a working model
            supportsTools: m.supported_parameters?.includes("tools") ?? true,
            supportsThinking: m.supported_parameters?.includes("reasoning") ?? false,
            inputCostPerMTok,
            outputCostPerMTok,
            source: "discovered" as const,
          };
        });
    } catch {
      return loadStaticCatalog().filter((m) => m.provider === this.id);
    }
  }

  async *stream(
    req: HarnessModelRequest,
    ctx: ProviderAuthContext,
    signal: AbortSignal,
  ): AsyncGenerator<ProviderEvent, void, unknown> {
    const key = await ctx.getSecret(KEY_ID);
    if (!key) {
      yield { type: "error", error: { kind: "auth", detail: "no API key configured (Settings → Providers)" } };
      return;
    }
    yield* streamOpenAIStyle(req, {
      endpoint: `${BASE}/chat/completions`,
      headers: { ...headers(key), ...(ctx.extraHeaders ?? {}) },
      model: req.model,
      signal,
    });
  }
}
