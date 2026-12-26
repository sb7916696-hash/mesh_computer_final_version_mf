/**
 * openai-style.ts — shared streaming core for every provider speaking the
 * OpenAI chat-completions wire format (openai, openrouter, zai-normalized,
 * openai-compat). Original implementation from public API docs.
 */
import type { CanonicalMessage } from "@harness-studio/shared";
import {
  ProviderRequestError,
  classifyProviderBody,
  classifyProviderStatus,
  type FinishReason,
  type HarnessModelRequest,
  type ProviderEvent,
} from "../types.js";
import { expectOk, readSseStream } from "../sse.js";
import { toOpenAITools } from "../normalize-tools.js";

export interface OpenAIStyleParams {
  endpoint: string;
  headers: Record<string, string>;
  model: string;
  /** extra request body knobs merged on top (e.g. reasoning effort) */
  body?: Record<string, unknown>;
  signal: AbortSignal;
}

function textOf(m: CanonicalMessage): string {
  return m.blocks
    .filter((b): b is Extract<typeof b, { kind: "text" }> => b.kind === "text")
    .map((b) => b.text)
    .join("\n\n");
}

function safeStringify(value: unknown): string {
  try {
    return JSON.stringify(value ?? {});
  } catch {
    return JSON.stringify({});
  }
}

/** Canonical blocks → OpenAI wire messages (incl. tool_calls / role "tool"). */
export function buildOpenAIMessages(req: HarnessModelRequest): Array<Record<string, unknown>> {
  const out: Array<Record<string, unknown>> = [];
  if (req.system) out.push({ role: "system", content: req.system });

  for (const m of req.messages) {
    const images = m.blocks.filter((b) => b.kind === "image");
    const toolUses = m.blocks.filter((b) => b.kind === "tool_use");
    const toolResults = m.blocks.filter((b) => b.kind === "tool_result");
    const texts = m.blocks.filter((b) => b.kind === "text");

    if (m.role === "system") {
      out.push({ role: "system", content: textOf(m) });
      continue;
    }

    for (const tr of toolResults) {
      if (tr.kind !== "tool_result") continue;
      out.push({
        role: "tool",
        tool_call_id: tr.toolUseId,
        content: tr.content.map((c) => (c.kind === "text" ? c.text : "[image attached in the next message]")).join("\n"),
      });
    }
    // Tool messages are text-only on this wire format, so images follow as a user message.
    const toolImages = toolResults.flatMap((tr) =>
      tr.kind === "tool_result"
        ? tr.content.flatMap((c) =>
            c.kind === "image"
              ? [{ type: "image_url" as const, image_url: { url: `data:${c.mediaType};base64,${c.data64}` } }]
              : [],
          )
        : [],
    );
    if (toolImages.length > 0) {
      out.push({ role: "user", content: [{ type: "text", text: "Image(s) returned by the tool above:" }, ...toolImages] });
    }

    const leftover: Array<string | { type: "image_url"; image_url: { url: string } }> = [];
    for (const b of texts) {
      if (b.kind === "text") leftover.push(b.text);
    }
    for (const b of images) {
      if (b.kind === "image") {
        leftover.push({
          type: "image_url",
          image_url: { url: `data:${b.mediaType};base64,${b.data64}` },
        });
      }
    }

    if (m.role === "user" && leftover.length > 0) {
      // Text only: one string. With images: a list of parts, where text must be {type:"text"} too —
      // a list holding bare strings is invalid ("messages[1].content[0] must be an object", OpenRouter,
      // 2026-11-09, for a user message with two text blocks).
      const onlyText = leftover.every((p) => typeof p === "string");
      out.push({
        role: "user",
        content: onlyText ? (leftover as string[]).join("\n\n") : leftover.map((p) => (typeof p === "string" ? { type: "text", text: p } : p)),
      });
    }

    if (m.role === "assistant") {
      const text = texts.map((t) => (t.kind === "text" ? t.text : "")).join("\n\n");
      const msg: Record<string, unknown> = { role: "assistant", content: text || null };
      if (toolUses.length > 0) {
        msg.tool_calls = toolUses
          .filter((u): u is Extract<typeof u, { kind: "tool_use" }> => u.kind === "tool_use")
          .map((u) => ({
            id: u.toolUseId,
            type: "function",
            function: { name: u.toolName, arguments: safeStringify(u.input) },
            // Google's compatible endpoint requires its signature back on each call.
            ...(u.signature !== undefined ? { extra_content: { google: { thought_signature: u.signature } } } : {}),
          }));
      }
      if (text || toolUses.length > 0) out.push(msg);
    }
  }
  return out;
}

/**
 * Adjusts a rejected request when the provider's error names the fix. Gateways
 * differ on these knobs: newer OpenAI models want `max_completion_tokens`, some
 * endpoints refuse `stream_options`, and models cap `max_tokens` below what we
 * asked for. Returns false when the failure is not one of those.
 */
export function recoverRequestBody(body: Record<string, unknown>, status: number, errorText: string): boolean {
  const text = errorText.toLowerCase();
  const limit = typeof body.max_tokens === "number" ? body.max_tokens : undefined;

  // OpenRouter: "You requested up to 16000 tokens, but can only afford 1234."
  const afford = /can only afford (\d+)/.exec(text);
  if (status === 402 && afford !== null && limit !== undefined) {
    const affordable = Number(afford[1]);
    if (affordable < 256 || affordable >= limit) return false;
    body.max_tokens = affordable;
    return true;
  }
  if (status !== 400 && status !== 422) return false;

  if (text.includes("reasoning_effort") && body.reasoning_effort !== undefined) {
    delete body.reasoning_effort;
    return true;
  }
  if (text.includes("max_completion_tokens") && limit !== undefined) {
    delete body.max_tokens;
    body.max_completion_tokens = limit;
    return true;
  }
  if (text.includes("stream_options") && body.stream_options !== undefined) {
    delete body.stream_options;
    return true;
  }
  if (text.includes("max_tokens") && limit !== undefined) {
    // "valid range ... is [1, 8192]", "must be less than or equal to 8192"
    const cap = /(?:\[\s*\d+\s*,\s*|less than or equal to\s*|<=\s*|at most\s*|maximum[^0-9]{0,24})(\d{3,})/.exec(text);
    if (cap !== null && Number(cap[1]) < limit) {
      body.max_tokens = Number(cap[1]);
      return true;
    }
  }
  return false;
}

interface OpenAiChunk {
  error?: { message?: string; type?: string; code?: string | number };
  model?: string;
  usage?: { prompt_tokens?: number; completion_tokens?: number } | null;
  choices?: Array<{
    index?: number;
    delta?: {
      content?: string | null;
      reasoning_content?: string | null;
      /** OpenRouter's name for the same stream */
      reasoning?: string | null;
      tool_calls?: Array<{
        index?: number;
        id?: string;
        function?: { name?: string; arguments?: string };
        extra_content?: { google?: { thought_signature?: string } };
      }>;
    };
    finish_reason?: string | null;
  }>;
}

function mapFinishReason(finish: string): FinishReason {
  switch (finish) {
    case "tool_calls":
    case "function_call":
      return "tool_use";
    case "length":
      return "length";
    default:
      return "stop";
  }
}

export async function* streamOpenAIStyle(
  req: HarnessModelRequest,
  params: OpenAIStyleParams,
): AsyncGenerator<ProviderEvent, void, unknown> {
  const body: Record<string, unknown> = {
    model: params.model,
    messages: buildOpenAIMessages(req),
    stream: true,
    stream_options: { include_usage: true },
    ...(req.maxTokens !== undefined ? { max_tokens: req.maxTokens } : {}),
    ...(req.temperature !== undefined ? { temperature: req.temperature } : {}),
    ...(req.stopSequences?.length ? { stop: req.stopSequences } : {}),
    // Only when the user asked: many gateways refuse parameters they don't know.
    ...(req.metadata?.thinking === true && typeof req.metadata.effort === "string"
      ? { reasoning_effort: ["xhigh", "max"].includes(req.metadata.effort) ? "high" : req.metadata.effort }
      : {}),
    ...(req.tools && req.tools.length > 0
      ? { tools: toOpenAITools(req.tools), tool_choice: "auto" }
      : {}),
    ...params.body,
  };

  let res: Response | undefined;
  for (let attempt = 0; ; attempt++) {
    try {
      res = await fetch(params.endpoint, {
        method: "POST",
        headers: { ...params.headers, "content-type": "application/json", accept: "text/event-stream" },
        body: JSON.stringify(body),
        signal: params.signal,
      });
    } catch (err) {
      if (params.signal.aborted) {
        yield { type: "finish", reason: "aborted" };
        return;
      }
      yield { type: "error", error: { kind: "network", detail: String(err).slice(0, 300) } };
      return;
    }

    try {
      await expectOk(res, "chat completion request failed");
      break;
    } catch (err) {
      if (err instanceof ProviderRequestError) {
        const status = err.providerError.status ?? 0;
        if (attempt < 2 && recoverRequestBody(body, status, err.providerError.detail)) continue;
        yield { type: "error", error: err.providerError };
        return;
      }
      throw err;
    }
  }

  if (!res.body) {
    yield { type: "error", error: { kind: "network", detail: "empty response body" } };
    return;
  }

  const toolBuffers = new Map<number, { id?: string; name?: string; args: string }>();
  let usageEmitted = false;
  let finishEmitted = false;
  let pendingFinish: FinishReason | null = null;

  try {
    for await (const chunk of readSseStream(res.body, params.signal)) {
      if (chunk.data === "[DONE]") break;
      let parsed: OpenAiChunk;
      try {
        parsed = JSON.parse(chunk.data) as OpenAiChunk;
      } catch {
        continue; // tolerate non-JSON keep-alives
      }
      if (parsed.error) {
        const detail = parsed.error.message ?? chunk.data;
        const code = Number(parsed.error.code);
        const status = Number.isFinite(code) && code >= 400 ? code : undefined;
        const base = status !== undefined ? classifyProviderStatus(status) : "invalid_request";
        yield {
          type: "error",
          error: {
            kind: classifyProviderBody(base, chunk.data),
            ...(status !== undefined ? { status } : {}),
            detail,
          },
        };
        return;
      }
      const choice = parsed.choices?.[0];
      if (!choice) {
        if (!usageEmitted && parsed.usage) {
          usageEmitted = true;
          yield {
            type: "usage",
            inputTokens: parsed.usage.prompt_tokens ?? 0,
            outputTokens: parsed.usage.completion_tokens ?? 0,
          };
        }
        continue;
      }
      const delta = choice.delta;
      if (delta?.content) yield { type: "text-delta", text: delta.content };
      const reasoning = delta?.reasoning_content ?? delta?.reasoning;
      if (reasoning) yield { type: "thinking-delta", text: reasoning };
      if (delta?.tool_calls) {
        for (const tc of delta.tool_calls) {
          const idx = tc.index ?? toolBuffers.size;
          let buf = toolBuffers.get(idx);
          if (!buf) {
            buf = { id: tc.id, name: tc.function?.name, args: "" };
            toolBuffers.set(idx, buf);
          }
          if (tc.id && !buf.id) buf.id = tc.id;
          if (tc.function?.name && !buf.name) buf.name = tc.function.name;
          if (tc.function?.arguments) {
            buf.args += tc.function.arguments;
          }
          yield {
            type: "tool-call",
            id: buf.id ?? `call_${idx}`,
            name: buf.name ?? "unknown",
            argsDelta: tc.function?.arguments ?? "",
            ...(tc.extra_content?.google?.thought_signature !== undefined
              ? { signature: tc.extra_content.google.thought_signature }
              : {}),
          };
        }
      }
      if (choice.finish_reason) {
        pendingFinish = mapFinishReason(choice.finish_reason);
      }
      if (!usageEmitted && parsed.usage) {
        usageEmitted = true;
        yield {
          type: "usage",
          inputTokens: parsed.usage.prompt_tokens ?? 0,
          outputTokens: parsed.usage.completion_tokens ?? 0,
        };
      }
    }

    if (pendingFinish !== null && !finishEmitted) {
      finishEmitted = true;
      yield { type: "finish", reason: pendingFinish };
    } else if (!finishEmitted) {
      yield { type: "finish", reason: "stop" };
    }
  } catch (err) {
    if (params.signal.aborted || (err as { name?: string }).name === "AbortError") {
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
