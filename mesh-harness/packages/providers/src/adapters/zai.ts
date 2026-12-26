/**
 * zai adapter (GLM Coding API; public docs): endpoint
 * https://api.z.ai/api/coding/paas/v4 — OpenAI-shaped wire, reasoning surfaced
 * through `reasoning_content`, tool streaming normalized to our events.
 */
import type {
  HarnessModelRequest,
  ModelInfo,
  ProviderAdapter,
  ProviderAuthContext,
  ProviderEvent,
} from "../types.js";
import { streamOpenAIStyle } from "./openai-style.js";

const DEFAULT_BASE = "https://api.z.ai/api/coding/paas/v4";
const KEY_ID = "provider:zai";

function headers(key: string): Record<string, string> {
  return { authorization: `Bearer ${key}` };
}

export class ZaiAdapter implements ProviderAdapter {
  readonly id = "zai" as const;
  readonly displayName = "Z.ai (GLM)";
  readonly capabilities = { vision: false, thinking: true, tools: true, batch: false };

  private base(ctx: ProviderAuthContext): string {
    return ctx.baseUrlOverride ?? DEFAULT_BASE;
  }

  /** The account's live model list; empty without a key, or if it can't be reached. */
  async listModels(ctx: ProviderAuthContext): Promise<ModelInfo[]> {
    const key = await ctx.getSecret(KEY_ID);
    if (!key) return [];
    try {
      const res = await fetch(`${this.base(ctx)}/models`, { headers: headers(key), signal: AbortSignal.timeout(10_000) });
      if (!res.ok) return [];
      const body = (await res.json()) as { data?: Array<{ id?: unknown }> };
      return (body.data ?? []).flatMap((row) =>
        typeof row.id === "string"
          ? [{
              provider: this.id,
              id: row.id,
              displayName: row.id,
              contextWindow: 128_000,
              maxOutputTokens: 0,
              supportsVision: false,
              supportsTools: true,
              supportsThinking: true,
              source: "discovered" as const,
            }]
          : [],
      );
    } catch {
      return [];
    }
  }

  /** Post OK → alive; 400 → endpoint alive (auth shape accepted, empty body). */
  async testConnection(ctx: ProviderAuthContext): Promise<{ ok: boolean; latencyMs: number; error?: string }> {
    const started = Date.now();
    try {
      const key = await ctx.getSecret(KEY_ID);
      if (!key) return { ok: false, latencyMs: 0, error: "no API key configured" };
      const res = await fetch(`${this.base(ctx)}/chat/completions`, {
        method: "POST",
        headers: { ...headers(key), "content-type": "application/json" },
        body: JSON.stringify({}), // deliberately empty → cheap authenticated probe
        signal: AbortSignal.timeout(5000),
      });
      if (res.ok || res.status === 400) return { ok: true, latencyMs: Date.now() - started };
      return { ok: false, latencyMs: Date.now() - started, error: `HTTP ${res.status}` };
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
      yield { type: "error", error: { kind: "auth", detail: "no API key configured (Settings → Providers)" } };
      return;
    }
    yield* streamOpenAIStyle(req, {
      endpoint: `${this.base(ctx)}/chat/completions`,
      headers: { ...headers(key), ...(ctx.extraHeaders ?? {}) },
      model: req.model,
      body: { stream_options: undefined }, // some GLM deployments reject stream_options
      signal,
    });
  }
}
