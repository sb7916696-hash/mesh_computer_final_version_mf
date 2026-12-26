/**
 * gemini adapter — Google GenAI `streamGenerateContent?alt=sse` (public docs).
 * `functionDeclarations` tools; function calls have NO provider ids, so we
 * synthesize unique ids and rebuild the id → name mapping from the transcript,
 * which keeps tool rounds valid across restarts. Model turns replay their
 * `functionCall` parts with thought signatures, as the API requires. The key
 * travels in a header so it never appears in a URL.
 */
import { randomUUID } from "node:crypto";
import type {
  HarnessModelRequest,
  ModelInfo,
  ProviderAdapter,
  ProviderAuthContext,
  ProviderEvent,
} from "../types.js";
import { ProviderRequestError, classifyProviderBody, classifyProviderStatus } from "../types.js";
import { loadStaticCatalog } from "../registry.js";
import { expectOk, readSseStream } from "../sse.js";
import { toGeminiTools } from "../normalize-tools.js";

const BASE = "https://generativelanguage.googleapis.com/v1beta";
const KEY_ID = "provider:gemini";
/** Documented placeholder for calls that did not originate from a Gemini model. */
const FOREIGN_CALL_SIGNATURE = "skip_thought_signature_validator";
const NON_CHAT_MODEL = /(?:tts|image|audio|live|embedding|aqa|robotics|computer-use)/i;

function headers(key: string): Record<string, string> {
  return { "x-goog-api-key": key };
}

interface GeminiPart {
  text?: string;
  thought?: boolean;
  thoughtSignature?: string;
  functionCall?: { name?: string; args?: Record<string, unknown> };
  functionResponse?: { name?: string; response?: Record<string, unknown> };
  inlineData?: { mimeType?: string; data?: string };
}

function asArgs(input: unknown): Record<string, unknown> {
  return input !== null && typeof input === "object" && !Array.isArray(input)
    ? (input as Record<string, unknown>)
    : {};
}

/** Canonical blocks → gemini `contents` (role user/model; functionCall/Response parts). */
export function buildGeminiContents(req: HarnessModelRequest): Array<{ role: string; parts: GeminiPart[] }> {
  const callNames = new Map<string, string>();
  for (const m of req.messages) {
    for (const b of m.blocks) {
      if (b.kind === "tool_use") callNames.set(b.toolUseId, b.toolName);
    }
  }
  const requiresSignature = /^gemini-[3-9]/.test(req.model);

  const out: Array<{ role: string; parts: GeminiPart[] }> = [];
  for (const m of req.messages) {
    if (m.role === "system") continue; // system instructions handled separately
    const parts: GeminiPart[] = [];
    let turnHasCall = false;
    for (const b of m.blocks) {
      switch (b.kind) {
        case "text":
          if (b.text.length > 0) parts.push({ text: b.text });
          break;
        case "thinking":
          // unverified (foreign-provider) thinking is never replayed as thought
          break;
        case "image":
          parts.push({ inlineData: { mimeType: b.mediaType, data: b.data64 } });
          break;
        case "tool_use": {
          const signature = b.signature ?? (requiresSignature && !turnHasCall ? FOREIGN_CALL_SIGNATURE : undefined);
          turnHasCall = true;
          parts.push({
            functionCall: { name: b.toolName, args: asArgs(b.input) },
            ...(signature !== undefined ? { thoughtSignature: signature } : {}),
          });
          break;
        }
        case "tool_result":
          parts.push({
            functionResponse: {
              name: callNames.get(b.toolUseId) ?? b.toolUseId,
              response: {
                result: b.content.map((c) => (c.kind === "text" ? c.text : "[image attached]")).join("\n"),
              },
            },
          });
          for (const c of b.content) {
            if (c.kind === "image") parts.push({ inlineData: { mimeType: c.mediaType, data: c.data64 } });
          }
          break;
      }
    }
    if (parts.length === 0) continue;
    out.push({ role: m.role === "assistant" ? "model" : "user", parts });
  }
  return out;
}

interface GeminiChunk {
  error?: { code?: number; message?: string; status?: string };
  candidates?: Array<{
    content?: { parts?: GeminiPart[] };
    finishReason?: string;
  }>;
  usageMetadata?: { promptTokenCount?: number; candidatesTokenCount?: number; thoughtsTokenCount?: number };
}

interface GeminiModelRow {
  name?: string;
  displayName?: string;
  inputTokenLimit?: number;
  outputTokenLimit?: number;
  supportedGenerationMethods?: string[];
  thinking?: boolean;
}

export class GeminiAdapter implements ProviderAdapter {
  readonly id = "gemini" as const;
  readonly displayName = "Google Gemini";
  readonly capabilities = { vision: true, thinking: true, tools: true, batch: false };

  /** Key configured → the account's live model list; otherwise the bundled catalog. */
  async listModels(ctx: ProviderAuthContext): Promise<ModelInfo[]> {
    const catalog = loadStaticCatalog().filter((m) => m.provider === this.id);
    const key = await ctx.getSecret(KEY_ID);
    if (!key) return catalog;
    try {
      const res = await fetch(`${BASE}/models?pageSize=1000`, {
        headers: { ...headers(key), accept: "application/json" },
        signal: AbortSignal.timeout(10_000),
      });
      await expectOk(res, "model catalog import failed");
      const body = (await res.json()) as { models?: GeminiModelRow[] };
      const rows = (body.models ?? [])
        .filter(
          (m) =>
            typeof m.name === "string" &&
            (m.supportedGenerationMethods ?? []).includes("generateContent") &&
            !NON_CHAT_MODEL.test(m.name),
        )
        // the `-latest` aliases keep working when dated versions are retired
        .sort((a, b) => Number(/-latest$/.test(b.name ?? "")) - Number(/-latest$/.test(a.name ?? "")));
      if (rows.length === 0) return catalog;
      return rows.map((m) => {
        const id = (m.name as string).replace(/^models\//, "");
        const known = catalog.find((c) => c.id === id);
        return {
          provider: this.id,
          id,
          displayName: m.displayName ?? known?.displayName ?? id,
          contextWindow: m.inputTokenLimit ?? known?.contextWindow ?? 0,
          maxOutputTokens: m.outputTokenLimit ?? known?.maxOutputTokens ?? 0,
          supportsVision: known?.supportsVision ?? true,
          supportsTools: known?.supportsTools ?? true,
          supportsThinking: m.thinking ?? known?.supportsThinking ?? false,
          ...(known?.inputCostPerMTok !== undefined ? { inputCostPerMTok: known.inputCostPerMTok } : {}),
          ...(known?.outputCostPerMTok !== undefined ? { outputCostPerMTok: known.outputCostPerMTok } : {}),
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
      const res = await fetch(`${BASE}/models?pageSize=1`, {
        headers: { ...headers(key), accept: "application/json" },
        signal: AbortSignal.timeout(5000),
      });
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
      yield { type: "error", error: { kind: "auth", detail: "no API key configured (Settings → Providers)" } };
      return;
    }

    const body: Record<string, unknown> = {
      contents: buildGeminiContents(req),
      generationConfig: {
        ...(req.maxTokens !== undefined ? { maxOutputTokens: req.maxTokens } : {}),
        ...(req.temperature !== undefined ? { temperature: req.temperature } : {}),
        ...(req.stopSequences?.length ? { stopSequences: req.stopSequences } : {}),
      },
      ...(req.system ? { systemInstruction: { parts: [{ text: req.system }] } } : {}),
      ...(req.tools && req.tools.length > 0 ? { tools: toGeminiTools(req.tools) } : {}),
    };

    const url = `${BASE}/models/${encodeURIComponent(req.model)}:streamGenerateContent?alt=sse`;
    let res: Response;
    try {
      res = await fetch(url, {
        method: "POST",
        headers: { ...headers(key), "content-type": "application/json", accept: "text/event-stream" },
        body: JSON.stringify(body),
        signal,
      });
    } catch (err) {
      if (signal.aborted) {
        yield { type: "finish", reason: "aborted" };
        return;
      }
      yield { type: "error", error: { kind: "network", detail: String(err).slice(0, 300) } };
      return;
    }

    try {
      await expectOk(res, "streamGenerateContent failed");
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
    let sawCall = false;
    let usage: NonNullable<GeminiChunk["usageMetadata"]> | null = null;

    try {
      for await (const chunk of readSseStream(res.body, signal)) {
        let ev: GeminiChunk;
        try {
          ev = JSON.parse(chunk.data) as GeminiChunk;
        } catch {
          continue;
        }
        if (ev.error) {
          const status = ev.error.code;
          const detail = ev.error.message ?? chunk.data;
          yield {
            type: "error",
            error: {
              kind: classifyProviderBody(status !== undefined ? classifyProviderStatus(status) : "invalid_request", detail),
              ...(status !== undefined ? { status } : {}),
              detail,
            },
          };
          return;
        }
        const cand = ev.candidates?.[0];
        if (cand?.content?.parts) {
          for (const part of cand.content.parts) {
            if (part.functionCall?.name) {
              sawCall = true;
              yield {
                type: "tool-call",
                id: `gemini_call_${randomUUID().replace(/-/g, "").slice(0, 16)}`,
                name: part.functionCall.name,
                argsDelta: JSON.stringify(part.functionCall.args ?? {}),
                ...(part.thoughtSignature !== undefined ? { signature: part.thoughtSignature } : {}),
              };
            } else if (part.thought && part.text) {
              yield { type: "thinking-delta", text: part.text };
            } else if (part.text) {
              yield { type: "text-delta", text: part.text };
            }
          }
        }
        if (cand?.finishReason && !finishEmitted) {
          finishEmitted = true;
          yield {
            type: "finish",
            reason: sawCall ? "tool_use" : cand.finishReason === "MAX_TOKENS" ? "length" : "stop",
          };
        }
        // Every chunk carries the running total, so only the last one counts.
        if (ev.usageMetadata) usage = ev.usageMetadata;
      }
      if (usage !== null) {
        yield {
          type: "usage",
          inputTokens: usage.promptTokenCount ?? 0,
          outputTokens: (usage.candidatesTokenCount ?? 0) + (usage.thoughtsTokenCount ?? 0),
        };
      }
      if (!finishEmitted) yield { type: "finish", reason: "stop" };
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
