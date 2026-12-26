/**
 * anthropic adapter — Messages API streaming (public docs, v1 API).
 * System prompt surfaced with cache_control; thinking blocks preserved with
 * signatures when the request asks for thinking. Current models take adaptive
 * thinking + effort; `budget_tokens` and sampling knobs are kept for the older
 * models that still require them, because the current ones reject them with 400.
 */
import type {
  HarnessModelRequest,
  ModelInfo,
  ProviderAdapter,
  ProviderAuthContext,
  ProviderErrorKind,
  ProviderEvent,
} from "../types.js";
import { ProviderRequestError } from "../types.js";
import { loadStaticCatalog } from "../registry.js";
import { expectOk, readSseStream } from "../sse.js";
import { toAnthropicTools } from "../normalize-tools.js";

const BASE = "https://api.anthropic.com/v1";
const KEY_ID = "provider:anthropic";
const VERSION = "2023-06-01";

/** Prefix on a thinking signature that marks an opaque `redacted_thinking` block. */
const REDACTED_PREFIX = "redacted:";

function headers(key: string): Record<string, string> {
  return { "x-api-key": key, "anthropic-version": VERSION };
}

/** Models from before adaptive thinking: Claude 3.x, Opus/Sonnet 4.0-4.5, Haiku 4.5. */
export function usesLegacyThinking(model: string): boolean {
  return /^claude-(?:[0-9]|instant|(?:opus|sonnet)-4(?:-[0-5])?(?:-\d{8})?$|haiku-4-5)/.test(model);
}

interface AnthropicModelRow {
  id?: string;
  display_name?: string;
  max_input_tokens?: number;
  max_tokens?: number;
  capabilities?: {
    image_input?: { supported?: boolean };
    thinking?: { supported?: boolean };
  };
}

interface AnthropicBlock {
  [k: string]: unknown;
}

/** Canonical blocks → Messages API request messages. */
export function buildAnthropicMessages(req: HarnessModelRequest): AnthropicBlock[] {
  const out: AnthropicBlock[] = [];
  for (const m of req.messages) {
    const content: AnthropicBlock[] = [];
    for (const b of m.blocks) {
      switch (b.kind) {
        case "text":
          if (b.text.length > 0) content.push({ type: "text", text: b.text });
          break;
        case "thinking":
          // Unsigned thinking came from another provider: it is not replayable
          // and must not be promoted to visible assistant text.
          if (b.signature?.startsWith(REDACTED_PREFIX)) {
            content.push({ type: "redacted_thinking", data: b.signature.slice(REDACTED_PREFIX.length) });
          } else if (b.signature) {
            content.push({ type: "thinking", thinking: b.text, signature: b.signature });
          }
          break;
        case "image":
          content.push({
            type: "image",
            source: { type: "base64", media_type: b.mediaType, data: b.data64 },
          });
          break;
        case "tool_use":
          content.push({ type: "tool_use", id: b.toolUseId, name: b.toolName, input: b.input ?? {} });
          break;
        case "tool_result":
          content.push({
            type: "tool_result",
            tool_use_id: b.toolUseId,
            content: b.content.map((c) =>
              c.kind === "text" ? { type: "text", text: c.text } : { type: "image", source: { type: "base64", media_type: c.mediaType, data: c.data64 } },
            ),
            ...(b.isError ? { is_error: true } : {}),
          });
          break;
      }
    }
    if (content.length === 0) continue;
    out.push({ role: m.role, content });
  }
  return out;
}

interface AnthropicEvent {
  type?: string;
  error?: { type?: string; message?: string };
  index?: number;
  message?: {
    usage?: {
      input_tokens?: number;
      cache_read_input_tokens?: number;
      cache_creation_input_tokens?: number;
    };
  };
  content_block?: { type?: string; id?: string; name?: string; text?: string; data?: string };
  delta?: {
    type?: string;
    text?: string;
    thinking?: string;
    signature?: string;
    partial_json?: string;
    stop_reason?: string;
    stop_details?: { category?: string | null; explanation?: string | null } | null;
  };
  usage?: { input_tokens?: number; output_tokens?: number };
}

function streamErrorKind(type: string | undefined): ProviderErrorKind {
  switch (type) {
    case "overloaded_error":
    case "api_error":
      return "overloaded";
    case "rate_limit_error":
      return "rate_limit";
    case "authentication_error":
    case "permission_error":
      return "auth";
    default:
      return "invalid_request";
  }
}

function mapStopReason(stop: string): "stop" | "tool_use" | "length" {
  switch (stop) {
    case "tool_use":
      return "tool_use";
    case "max_tokens":
      return "length";
    default:
      return "stop";
  }
}

export class AnthropicAdapter implements ProviderAdapter {
  readonly id = "anthropic" as const;
  readonly displayName = "Anthropic";
  readonly capabilities = { vision: true, thinking: true, tools: true, batch: true };

  /** Key configured → the account's live model list; otherwise the bundled catalog. */
  async listModels(ctx: ProviderAuthContext): Promise<ModelInfo[]> {
    const catalog = loadStaticCatalog().filter((m) => m.provider === this.id);
    const key = await ctx.getSecret(KEY_ID);
    if (!key) return catalog;
    try {
      const res = await fetch(`${BASE}/models?limit=1000`, {
        headers: { ...headers(key), accept: "application/json" },
        signal: AbortSignal.timeout(10_000),
      });
      await expectOk(res, "model catalog import failed");
      const body = (await res.json()) as { data?: AnthropicModelRow[] };
      const rows = (body.data ?? []).filter((m): m is AnthropicModelRow & { id: string } => typeof m.id === "string");
      if (rows.length === 0) return catalog;
      return rows.map((m) => {
        const known = catalog.find((c) => c.id === m.id);
        return {
          provider: this.id,
          id: m.id,
          displayName: m.display_name ?? known?.displayName ?? m.id,
          contextWindow: m.max_input_tokens ?? known?.contextWindow ?? 200_000,
          maxOutputTokens: m.max_tokens ?? known?.maxOutputTokens ?? 8192,
          supportsVision: m.capabilities?.image_input?.supported ?? known?.supportsVision ?? true,
          supportsTools: true,
          supportsThinking: m.capabilities?.thinking?.supported ?? known?.supportsThinking ?? false,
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
      const res = await fetch(`${BASE}/models?limit=1`, {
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

    const system = req.system
      ? [{ type: "text", text: req.system, cache_control: { type: "ephemeral" } }]
      : undefined;

    const legacy = usesLegacyThinking(req.model);
    const tools = req.tools && req.tools.length > 0 ? toAnthropicTools(req.tools) : undefined;
    const body: Record<string, unknown> = {
      model: req.model,
      max_tokens: req.maxTokens ?? 16_000,
      stream: true,
      ...(system ? { system } : {}),
      messages: buildAnthropicMessages(req),
      ...(legacy && req.temperature !== undefined ? { temperature: req.temperature } : {}),
      ...(req.stopSequences?.length ? { stop_sequences: req.stopSequences } : {}),
      // Eager streaming shows large Write/Edit inputs as they are generated. The
      // assembler only accepts inputs that parse, and the tool registry validates them.
      ...(tools ? { tools: legacy ? tools : tools.map((t) => ({ ...t, eager_input_streaming: true })) } : {}),
      ...(req.metadata?.thinking === true
        ? legacy
          ? { thinking: { type: "enabled", budget_tokens: 2048 } }
          : { thinking: { type: "adaptive", display: "summarized" }, output_config: { effort: typeof req.metadata.effort === "string" ? req.metadata.effort : "high" } }
        : {}),
    };

    let res: Response;
    try {
      res = await fetch(`${BASE}/messages`, {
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
      await expectOk(res, "messages request failed");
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
    /** content index → tool-use identity, from content_block_start events. */
    const toolBlocks = new Map<number, { id: string; name: string }>();
    const toolsWithInput = new Set<string>();
    try {
      for await (const chunk of readSseStream(res.body, signal)) {
        let ev: AnthropicEvent;
        try {
          ev = JSON.parse(chunk.data) as AnthropicEvent;
        } catch {
          continue;
        }
        switch (ev.type) {
          case "message_start":
            if (ev.message?.usage?.input_tokens !== undefined) {
              const u = ev.message.usage;
              yield {
                type: "usage",
                inputTokens: (u.input_tokens ?? 0) + (u.cache_read_input_tokens ?? 0) + (u.cache_creation_input_tokens ?? 0),
                outputTokens: 0,
              };
            }
            break;
          case "content_block_start": {
            if (ev.index !== undefined && ev.content_block?.type === "tool_use") {
              toolBlocks.set(ev.index, {
                id: ev.content_block.id ?? `toolu_${ev.index}`,
                name: ev.content_block.name ?? "unknown",
              });
            } else if (ev.content_block?.type === "redacted_thinking" && ev.content_block.data) {
              yield { type: "thinking-delta", text: "", signature: REDACTED_PREFIX + ev.content_block.data };
            }
            break;
          }
          case "content_block_stop": {
            // A no-argument tool may close without any input_json_delta; its
            // arguments are still the empty object.
            const meta = ev.index !== undefined ? toolBlocks.get(ev.index) : undefined;
            if (meta !== undefined && !toolsWithInput.has(meta.id)) {
              yield { type: "tool-call", id: meta.id, name: meta.name, argsDelta: "{}" };
            }
            break;
          }
          case "content_block_delta":
            if (ev.delta?.type === "text_delta" && ev.delta.text) {
              yield { type: "text-delta", text: ev.delta.text };
            } else if (ev.delta?.type === "thinking_delta" && ev.delta.thinking) {
              yield { type: "thinking-delta", text: ev.delta.thinking };
            } else if (ev.delta?.type === "signature_delta" && ev.delta.signature) {
              yield { type: "thinking-delta", text: "", signature: ev.delta.signature };
            } else if (ev.delta?.type === "input_json_delta" && ev.index !== undefined) {
              const meta = toolBlocks.get(ev.index) ?? {
                id: `toolu_${ev.index}`,
                name: "unknown",
              };
              if ((ev.delta.partial_json ?? "") === "") break;
              toolsWithInput.add(meta.id);
              yield {
                type: "tool-call",
                id: meta.id,
                name: meta.name,
                argsDelta: ev.delta.partial_json ?? "",
              };
            }
            break;
          case "message_delta":
            if (ev.usage?.output_tokens !== undefined) {
              yield { type: "usage", inputTokens: 0, outputTokens: ev.usage.output_tokens ?? 0 };
            }
            if (ev.delta?.stop_reason === "refusal") {
              const why = ev.delta.stop_details?.explanation ?? ev.delta.stop_details?.category;
              yield {
                type: "error",
                error: {
                  kind: "invalid_request",
                  detail: "The model declined this request" + (why ? ": " + why : "."),
                },
              };
              return;
            }
            if (ev.delta?.stop_reason && !finishEmitted) {
              finishEmitted = true;
              yield { type: "finish", reason: mapStopReason(ev.delta.stop_reason) };
            }
            break;
          case "error":
            yield {
              type: "error",
              error: { kind: streamErrorKind(ev.error?.type), detail: ev.error?.message ?? chunk.data },
            };
            return;
          default:
            break;
        }
      }
      if (!finishEmitted) {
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
