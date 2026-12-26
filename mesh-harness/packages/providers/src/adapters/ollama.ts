/**
 * ollama adapter — local auto-discovery at http://localhost:11434 (public
 * docs). /api/chat with stream:true NDJSON; zero API key required.
 */
import { randomUUID } from "node:crypto";
import type {
  HarnessModelRequest,
  ModelInfo,
  ProviderAdapter,
  ProviderAuthContext,
  ProviderEvent,
} from "../types.js";
import { ProviderRequestError } from "../types.js";
import { loadStaticCatalog } from "../registry.js";
import { expectOk, readNdjsonStream } from "../sse.js";
import { toOpenAITools } from "../normalize-tools.js";
import { buildOpenAIMessages } from "./openai-style.js";

const DEFAULT_BASE = "http://localhost:11434";

function base(ctx: ProviderAuthContext): string {
  return ctx.baseUrlOverride ?? DEFAULT_BASE;
}

/**
 * The OpenAI message shape, adjusted where Ollama's API differs: tool arguments
 * are an object rather than a JSON string, content is always a string, and images
 * go in their own `images` field as bare base64.
 */
export function toOllamaMessages(req: HarnessModelRequest): Array<Record<string, unknown>> {
  return buildOpenAIMessages(req).map((message) => {
    const out: Record<string, unknown> = { ...message };
    if (Array.isArray(message.tool_calls)) {
      out.content = message.content ?? "";
      out.tool_calls = (message.tool_calls as Array<{ function: { name: string; arguments: string } }>).map((call) => ({
        function: { name: call.function.name, arguments: JSON.parse(call.function.arguments) as unknown },
      }));
    }
    if (Array.isArray(message.content)) {
      const parts = message.content as Array<string | { type?: string; text?: string; image_url?: { url: string } }>;
      out.content = parts.map((p) => (typeof p === "string" ? p : p.text ?? "")).filter((t) => t !== "").join("\n");
      out.images = parts.flatMap((p) => (typeof p === "object" && p.image_url !== undefined ? [p.image_url.url.replace(/^data:[^,]*,/, "")] : []));
    }
    return out;
  });
}

interface OllamaChatMsg {
  role?: string;
  content?: string;
  thinking?: string;
  tool_calls?: Array<{ function?: { name?: string; arguments?: unknown } }>;
}

interface OllamaChunk {
  model?: string;
  message?: OllamaChatMsg;
  done?: boolean;
  done_reason?: string;
  prompt_eval_count?: number;
  eval_count?: number;
  error?: string;
}

export class OllamaAdapter implements ProviderAdapter {
  readonly id = "ollama" as const;
  readonly displayName = "Ollama (local)";
  readonly capabilities = { vision: false, thinking: false, tools: true, batch: false };

  async listModels(ctx: ProviderAuthContext): Promise<ModelInfo[]> {
    const fallback = loadStaticCatalog().filter((m) => m.provider === this.id);
    const catalog = new Map(fallback.map((m) => [m.id, m]));
    try {
      const res = await fetch(`${base(ctx)}/api/tags`, { signal: AbortSignal.timeout(3000) });
      if (!res.ok) return fallback;
      const body = (await res.json()) as { models?: Array<{ name?: string }> };
      const discovered: ModelInfo[] = (body.models ?? [])
        .filter((m): m is { name: string } => typeof m.name === "string")
        .map((m) => {
          const known = catalog.get(m.name);
          return {
            provider: this.id,
            id: m.name,
            displayName: known?.displayName,
            contextWindow: known?.contextWindow ?? 0,
            maxOutputTokens: known?.maxOutputTokens ?? 0,
            supportsVision: known?.supportsVision ?? false,
            supportsTools: true, // tag inference; user can override via config
            supportsThinking: known?.supportsThinking ?? false,
            source: "discovered" as const,
          };
        });
      return discovered.length > 0 ? discovered : fallback;
    } catch {
      return fallback;
    }
  }

  async testConnection(ctx: ProviderAuthContext): Promise<{ ok: boolean; latencyMs: number; error?: string }> {
    const started = Date.now();
    try {
      const res = await fetch(`${base(ctx)}/api/version`, { signal: AbortSignal.timeout(3000) });
      return { ok: res.ok, latencyMs: Date.now() - started, error: res.ok ? undefined : `HTTP ${res.status}` };
    } catch (err) {
      return {
        ok: false,
        latencyMs: Date.now() - started,
        error: `ollama not reachable at ${base(ctx)} (${String(err).slice(0, 120)})`,
      };
    }
  }

  async *stream(
    req: HarnessModelRequest,
    ctx: ProviderAuthContext,
    signal: AbortSignal,
  ): AsyncGenerator<ProviderEvent, void, unknown> {
    const body: Record<string, unknown> = {
      model: req.model,
      messages: toOllamaMessages(req),
      stream: true,
      options: {
        ...(req.maxTokens !== undefined ? { num_predict: req.maxTokens } : {}),
        ...(req.temperature !== undefined ? { temperature: req.temperature } : {}),
        ...(req.stopSequences?.length ? { stop: req.stopSequences } : {}),
      },
      ...(req.tools && req.tools.length > 0
        ? { tools: toOpenAITools(req.tools) }
        : {}),
      ...(req.metadata?.thinking === true ? { think: true } : {}),
    };

    let res: Response;
    try {
      res = await fetch(`${base(ctx)}/api/chat`, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify(body),
        signal,
      });
    } catch (err) {
      if (signal.aborted) {
        yield { type: "finish", reason: "aborted" };
        return;
      }
      yield {
        type: "error",
        error: { kind: "network", detail: `ollama not reachable at ${base(ctx)} (${String(err).slice(0, 200)})` },
      };
      return;
    }

    try {
      await expectOk(res, "chat request failed");
    } catch (err) {
      if (err instanceof ProviderRequestError) {
        yield { type: "error", error: err.providerError };
        return;
      }
      throw err;
    }

    if (!res.body) {
      yield { type: "error", error: { kind: "network", detail: "empty response body" } };
      return;
    }

    let finishEmitted = false;
    let usageInput = 0;
    let usageOutput = 0;
    try {
      for await (const chunkMsg of readNdjsonStream(res.body, signal)) {
        const chunk = chunkMsg as OllamaChunk;
        if (chunk.error) {
          yield { type: "error", error: { kind: "invalid_request", detail: chunk.error } };
          return;
        }
        const msg = chunk.message;
        if (msg) {
          if (msg.thinking) yield { type: "thinking-delta", text: msg.thinking };
          if (msg.content) yield { type: "text-delta", text: msg.content };
          if (msg.tool_calls) {
            for (const tc of msg.tool_calls) {
              if (!tc.function?.name) continue;
              // Ollama sends no ids, and a repeated id would merge two calls into one.
              yield {
                type: "tool-call",
                id: `ollama_${tc.function.name}_${randomUUID().replace(/-/g, "").slice(0, 10)}`,
                name: tc.function.name,
                argsDelta: JSON.stringify(tc.function.arguments ?? {}),
              };
            }
          }
        }
        if (chunk.done) {
          usageInput = chunk.prompt_eval_count ?? usageInput;
          usageOutput = chunk.eval_count ?? usageOutput;
          if (!finishEmitted) {
            finishEmitted = true;
            const reason =
              chunk.done_reason === "length" ? "length" : msg?.tool_calls ? "tool_use" : "stop";
            yield { type: "usage", inputTokens: usageInput, outputTokens: usageOutput };
            yield { type: "finish", reason };
          }
        }
      }
      if (!finishEmitted) {
        yield { type: "usage", inputTokens: usageInput, outputTokens: usageOutput };
        yield { type: "finish", reason: "stop" };
      }
    } catch (err) {
      if (signal.aborted || (err as { name?: string }).name === "AbortError") {
        if (!finishEmitted) yield { type: "finish", reason: "aborted" };
        return;
      }
      if (err instanceof ProviderRequestError) {
        yield { type: "error", error: err.providerError };
        return;
      }
      yield { type: "error", error: { kind: "network", detail: String(err).slice(0, 300) } };
    }
  }
}
