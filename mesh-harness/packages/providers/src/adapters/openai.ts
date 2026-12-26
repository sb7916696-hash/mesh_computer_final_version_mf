/** openai adapter — api.openai.com chat completions (public API docs). */
import type {
  ModelInfo,
  ProviderAdapter,
  ProviderAuthContext,
  ProviderEvent,
  HarnessModelRequest,
} from "../types.js";
import { loadStaticCatalog } from "../registry.js";
import { probeOpenAIStyle } from "../sse.js";
import { streamOpenAIStyle } from "./openai-style.js";

const BASE = "https://api.openai.com/v1";
const KEY_ID = "provider:openai";

const CHAT_MODEL = /^(?:gpt-|o[0-9]|chatgpt-)/;
const NON_CHAT_MODEL = /(?:audio|realtime|transcribe|tts|image|embedding|search|instruct)/;

function headers(key: string): Record<string, string> {
  return { authorization: `Bearer ${key}` };
}

export class OpenAIAdapter implements ProviderAdapter {
  readonly id = "openai" as const;
  readonly displayName = "OpenAI";
  readonly capabilities = { vision: true, thinking: false, tools: true, batch: false };

  /** Key configured → the account's chat models; otherwise the bundled catalog. */
  async listModels(ctx: ProviderAuthContext): Promise<ModelInfo[]> {
    const catalog = loadStaticCatalog().filter((m) => m.provider === this.id);
    const key = await ctx.getSecret(KEY_ID);
    if (!key) return catalog;
    try {
      const res = await probeOpenAIStyle(`${BASE}/models`, headers(key));
      if (!res.ok) return catalog;
      const body = (await res.json()) as { data?: Array<{ id?: string }> };
      const ids = (body.data ?? [])
        .map((m) => m.id)
        .filter((id): id is string => typeof id === "string" && CHAT_MODEL.test(id) && !NON_CHAT_MODEL.test(id));
      if (ids.length === 0) return catalog;
      return ids.sort().map((id) => {
        const known = catalog.find((c) => c.id === id);
        return known ?? {
          provider: this.id,
          id,
          contextWindow: 128_000,
          maxOutputTokens: 16_384,
          supportsVision: true,
          supportsTools: true,
          supportsThinking: false,
          source: "discovered" as const,
        };
      });
    } catch {
      return catalog;
    }
  }

  async testConnection(ctx: ProviderAuthContext): Promise<{ ok: boolean; latencyMs: number; error?: string }> {
    const started = Date.now();
    try {
      const key = await ctx.getSecret(KEY_ID);
      if (!key) return { ok: false, latencyMs: 0, error: "no API key configured" };
      const res = await probeOpenAIStyle(`${BASE}/models`, headers(key));
      return { ok: res.ok, latencyMs: Date.now() - started, error: res.ok ? undefined : `HTTP ${res.status}` };
    } catch (err) {
      return { ok: false, latencyMs: Date.now() - started, error: String(err).slice(0, 200) };
    }
  }

  async *stream(
    req: HarnessModelRequest,
    ctx: ProviderAuthContext,
    signal: AbortSignal,
  ): AsyncGenerator<ProviderEvent, void, unknown> {
    const key = await ctx.getSecret(KEY_ID);
    if (!key) {
      yield {
        type: "error",
        error: { kind: "auth", detail: "no API key configured (Settings → Providers or /model)" },
      };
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
