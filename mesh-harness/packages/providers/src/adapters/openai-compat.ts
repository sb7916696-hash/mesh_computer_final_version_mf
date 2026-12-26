/**
 * openai-compat adapter — user-defined custom profiles (master §8: name,
 * baseUrl, optional vault key, custom headers). The profile name IS the vault
 * key suffix so multiple compat profiles can coexist: `provider:<profile>`.
 *
 * Live catalog: when a key (or keyless local endpoint) is reachable, models are
 * fetched from `GET {baseUrl}/models` and imported instead of the placeholder.
 * Models with zero prompt/completion pricing are labelled "… (free)".
 */
import type {
  HarnessModelRequest,
  ModelInfo,
  ProviderAdapter,
  ProviderAuthContext,
  ProviderEvent,
} from "../types.js";
import { expectOk, probeOpenAIStyle } from "../sse.js";
import { freeLabel as freeLabelShared } from "../free-label.js";
import { streamOpenAIStyle } from "./openai-style.js";

export interface OpenAICompatProfile {
  name: string;
  baseUrl: string;
  apiKeyRef?: string; // vault key: "provider:<profile>"
  extraHeaders?: Record<string, string>;
  /** capability overrides surfaced in the UI model picker (spec 16) */
  contextWindow?: number;
  maxOutputTokens?: number;
  supportsTools?: boolean;
  supportsVision?: boolean;
  supportsThinking?: boolean;
  /** For a service with no model list: the ids the user named. */
  modelIds?: string[];
  /**
   * Extra fields merged into every chat-completion body. Local servers need
   * this (`chat_template_kwargs` to disable Qwen3 reasoning, for example);
   * hosted gateways ignore it.
   */
  extraBody?: Record<string, unknown>;
}

export interface OpenAICompatOptions {
  profile: OpenAICompatProfile;
}

interface CompatModelRow {
  id?: string;
  name?: string;
  context_length?: number;
  max_context_length?: number;
  context_window?: number;
  architecture?: { input_modalities?: string[] };
  pricing?: { prompt?: string | number; completion?: string | number };
  /** some gateways expose a top-level free flag */
  free?: boolean;
}

function toNumber(v: string | number | undefined): number | undefined {
  if (v === undefined) return undefined;
  const n = typeof v === "number" ? v : Number(v);
  return Number.isFinite(n) ? n : undefined;
}

/** Marks a display name as free: "Name (free)". Idempotent. */
export function freeLabel(name: string): string {
  return freeLabelShared(name);
}

export class OpenAICompatAdapter implements ProviderAdapter {
  readonly id = "openai-compat" as const;
  readonly displayName: string;
  readonly capabilities: ProviderAdapter["capabilities"];

  constructor(private readonly options: OpenAICompatOptions) {
    this.displayName = options.profile.name;
    this.capabilities = {
      vision: options.profile.supportsVision ?? false,
      thinking: options.profile.supportsThinking ?? false,
      tools: options.profile.supportsTools ?? true,
      batch: false,
    };
  }

  private keyId(): string {
    return this.options.profile.apiKeyRef ?? `provider:${this.options.profile.name}`;
  }

  private headers(key: string | null): Record<string, string> {
    return {
      ...(key !== null && key !== undefined && key.length > 0 ? { authorization: `Bearer ${key}` } : {}),
      ...(this.options.profile.extraHeaders ?? {}),
    };
  }

  /**
   * Live catalog import. Key present (or keyless local endpoint) → fetch
   * `{baseUrl}/models`. Failure/no key → single placeholder profile entry.
   * Free models (zero price, or `free: true`) are named "… (free)".
   */
  async listModels(ctx: ProviderAuthContext): Promise<ModelInfo[]> {
    const p = this.options.profile;
    const key = await ctx.getSecret(this.keyId());
    const placeholder: ModelInfo = {
      provider: this.id,
      id: `${p.name}/*`,
      displayName: p.name,
      contextWindow: p.contextWindow ?? 0,
      maxOutputTokens: p.maxOutputTokens ?? 0,
      supportsVision: p.supportsVision ?? false,
      supportsTools: p.supportsTools ?? true,
      supportsThinking: p.supportsThinking ?? false,
      source: "config",
    };

    if (key === null || key === undefined || key.length === 0) {
      // keyless local endpoints (ollama, lmstudio, llama.cpp) are still probed
      const isLocal = /^https?:\/\/(127\.0\.0\.1|localhost|\[::1\])/i.test(p.baseUrl);
      if (!isLocal) return [placeholder];
    }

    try {
      const res = await fetch(`${p.baseUrl.replace(/\/$/, "")}/models`, {
        headers: this.headers(key),
        signal: AbortSignal.timeout(10_000),
      });
      await expectOk(res, "model catalog import failed");
      const body = (await res.json()) as { data?: CompatModelRow[] };
      const rows = (body.data ?? []).filter((m): m is CompatModelRow & { id: string } => typeof m.id === "string");
      if (rows.length === 0) return [placeholder];

      return rows.map((m) => {
        const inputCost = toNumber(m.pricing?.prompt);
        const outputCost = toNumber(m.pricing?.completion);
        // OpenRouter-style per-token pricing → per-1M; already-per-1M gateways pass through.
        const inputPerMTok =
          inputCost !== undefined ? (inputCost < 1 ? inputCost * 1_000_000 : inputCost) : undefined;
        const outputPerMTok =
          outputCost !== undefined ? (outputCost < 1 ? outputCost * 1_000_000 : outputCost) : undefined;
        const isFree =
          m.free === true ||
          (inputPerMTok === 0 && outputPerMTok === 0) ||
          (inputCost === 0 && outputCost === 0);        const baseName = typeof m.name === "string" ? m.name : m.id;
        return {
          provider: this.id,
          id: m.id,
          displayName: isFree ? freeLabel(baseName) : baseName,
          contextWindow:
            m.context_length ?? m.max_context_length ?? m.context_window ?? p.contextWindow ?? 0,
          maxOutputTokens: p.maxOutputTokens ?? 0,
          supportsVision: (m.architecture?.input_modalities ?? []).includes("image") || (p.supportsVision ?? false),
          supportsTools: p.supportsTools ?? true,
          supportsThinking: p.supportsThinking ?? false,
          ...(inputPerMTok !== undefined ? { inputCostPerMTok: inputPerMTok } : {}),
          ...(outputPerMTok !== undefined ? { outputCostPerMTok: outputPerMTok } : {}),
          source: "discovered" as const,
        };
      });
    } catch {
      return [placeholder];
    }
  }

  async testConnection(ctx: ProviderAuthContext): Promise<{ ok: boolean; latencyMs: number; error?: string }> {
    const started = Date.now();
    try {
      const key = await ctx.getSecret(this.keyId());
      const res = await probeOpenAIStyle(
        `${this.options.profile.baseUrl.replace(/\/$/, "")}/models`,
        this.headers(key),
      );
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
    const key = await ctx.getSecret(this.keyId());
    const isLocal = /^https?:\/\/(127\.0\.0\.1|localhost|\[::1\])/i.test(this.options.profile.baseUrl);
    if (!key && !isLocal) {
      yield {
        type: "error",
        error: { kind: "auth", detail: `no API key configured for ${this.displayName} (Settings → Providers)` },
      };
      return;
    }
    yield* streamOpenAIStyle(req, {
      endpoint: `${this.options.profile.baseUrl.replace(/\/$/, "")}/chat/completions`,
      headers: {
        ...this.headers(key),
        ...(ctx.extraHeaders ?? {}),
      },
      model: req.model,
      signal,
      ...(this.options.profile.extraBody !== undefined ? { body: this.options.profile.extraBody } : {}),
    });
  }
}
