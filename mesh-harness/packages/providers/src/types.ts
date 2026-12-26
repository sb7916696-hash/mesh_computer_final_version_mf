/**
 * Unified provider contract (spec: docs/spec/providers.md; master prompt §8.1).
 * Adapters translate canonical blocks (packages/shared/messages.ts) to wire
 * formats and emit normalized events; the agent loop never specializes on a
 * provider.
 */
import { z } from "zod";
import type { CanonicalMessage } from "@harness-studio/shared";

export const PROVIDER_IDS = [
  "anthropic",
  "openai",
  "gemini",
  "openrouter",
  "zai",
  "ollama",
  "openai-compat",
] as const;
export type ProviderId = (typeof PROVIDER_IDS)[number];

/** Vault key id: "provider:<id>" or "mcp:<server>:<field>" (spec 15). */
export interface ProviderAuthContext {
  /** Resolved by the vault at call time only — never cached here. */
  getSecret(keyId: string): Promise<string | null>;
  signal?: AbortSignal;
  /** Per-profile endpoint override (openai-compat, zai, local gateways). */
  baseUrlOverride?: string;
  extraHeaders?: Record<string, string>;
}

export interface ModelInfo {
  provider: ProviderId;
  id: string;
  displayName?: string;
  /** tokens; 0 = unknown (e.g. dynamically discovered without metadata) */
  contextWindow: number;
  maxOutputTokens: number;
  supportsVision: boolean;
  supportsTools: boolean;
  supportsThinking: boolean;
  /** USD per 1M tokens (public pricing; omit when unknown) */
  inputCostPerMTok?: number;
  outputCostPerMTok?: number;
  source: "catalog" | "discovered" | "config";
}

export const ModelInfoSchema = z.object({
  provider: z.enum(PROVIDER_IDS),
  id: z.string().min(1),
  displayName: z.string().optional(),
  contextWindow: z.number().int().min(0),
  maxOutputTokens: z.number().int().min(0),
  supportsVision: z.boolean(),
  supportsTools: z.boolean(),
  supportsThinking: z.boolean(),
  inputCostPerMTok: z.number().min(0).optional(),
  outputCostPerMTok: z.number().min(0).optional(),
  source: z.enum(["catalog", "discovered", "config"]).default("catalog"),
});

/** JSON-Schema (draft-07) tool parameter space, as produced by zodToDraft07(). */
export type ToolParameters = Record<string, unknown>;

export interface ToolSchema {
  name: string;
  description: string;
  parameters: ToolParameters;
}

export interface HarnessModelRequest {
  model: string;
  system?: string;
  messages: CanonicalMessage[];
  tools?: ToolSchema[];
  maxTokens?: number;
  temperature?: number;
  stopSequences?: string[];
  /** request-scoped metadata, e.g. `{ thinking: true }`, cache hints */
  metadata?: Record<string, unknown>;
}

export type FinishReason = "stop" | "tool_use" | "length" | "aborted";

export type ProviderEvent =
  | { type: "text-delta"; text: string }
  | { type: "thinking-delta"; text: string; signature?: string }
  | { type: "tool-call"; id: string; name: string; argsDelta: string; signature?: string }
  | {
      type: "usage";
      inputTokens: number;
      outputTokens: number;
      /** The model call these tokens belong to; one usage row per call id, never two. */
      callId?: string;
      /** Where the numbers came from: the provider's structured usage field, or an agent's own report. */
      source?: "provider" | "agent-report";
      /** The figure includes the agent's own hidden prompt, not just the user's conversation. */
      includesAgentOverhead?: boolean;
    }
  /**
   * The model just tried gave up before any output and the next one takes the same step (the
   * router's fallback). Closes that model's invocation record as failed.
   */
  | { type: "attempt-failed"; reason: string; state?: string }
  /** Who really answered this call: the app (provider or CLI agent), its model, and how it was reached. */
  | {
      type: "answered-by";
      appId: string;
      modelId: string | null;
      transport: string;
      /** "reported": the agent said which model answered; "requested": only the model asked for is known. */
      modelSource?: "reported" | "requested";
    }
  | { type: "finish"; reason: FinishReason }
  | { type: "error"; error: ProviderError };

export type ProviderErrorKind =
  | "auth"
  | "payment_required"
  | "rate_limit"
  | "overloaded"
  | "context_overflow"
  | "invalid_request"
  | "network"
  | "aborted"
  | "unknown";

export interface ProviderError {
  kind: ProviderErrorKind;
  status?: number;
  /** Backoff hint from_retry-after headers, ms (rate_limit / network). */
  retryAfterMs?: number;
  /** An absolute time the provider said the limit resets (rate-limit headers, "try again in 6m0s"), epoch ms. */
  resetAt?: number;
  detail: string;
}

/** Thrown by adapters on transport/request failure; carries a mapped error. */
export class ProviderRequestError extends Error {
  readonly providerError: ProviderError;
  constructor(providerError: ProviderError) {
    super(providerError.detail);
    this.name = "ProviderRequestError";
    this.providerError = providerError;
  }
}

/** HTTP status → error kind (provider-agnostic fallback; body patterns refine). */
export function classifyProviderStatus(status: number): ProviderErrorKind {
  switch (status) {
    case 401:
    case 403:
      return "auth";
    case 402:
      return "payment_required";
    case 429:
      return "rate_limit";
    case 408:
    case 504:
      return "network";
    case 409:
      return "invalid_request";
    case 400:
    case 404:
    case 405:
    case 413:
    case 422:
      return "invalid_request";
    case 500:
    case 502:
    case 503:
      return "overloaded";
    default:
      return "unknown";
  }
}

/** Refines the status classification with provider body keyword patterns. */
export function classifyProviderBody(kind: ProviderErrorKind, bodyText: string): ProviderErrorKind {
  const b = bodyText.toLowerCase();
  if (
    b.includes("context_length_exceeded") ||
    b.includes("context length") ||
    b.includes("prompt is too long") ||
    b.includes("maximum context")
  ) {
    return "context_overflow";
  }
  // A per-minute limit is worded like a billing quota, but a short wait clears it.
  if (kind === "rate_limit" && /retrydelay|retry in \d|per ?minute|perminute/.test(b)) return "rate_limit";
  if (
    kind === "payment_required" ||
    b.includes("insufficient credits") ||
    b.includes("insufficient_quota") ||
    b.includes("insufficient quota") ||
    b.includes("never purchased credits") ||
    b.includes("exceeded your current quota") ||
    b.includes("billing hard limit")
  ) {
    return "payment_required";
  }
  if (kind === "invalid_request" && (b.includes("overloaded") || b.includes("high demand"))) {
    return "overloaded";
  }
  return kind;
}

/** Billing pages per provider, used when the error body carries no URL. */
const BILLING_URLS: Partial<Record<ProviderId, string>> = {
  anthropic: "https://console.anthropic.com/settings/billing",
  openai: "https://platform.openai.com/settings/organization/billing/overview",
  openrouter: "https://openrouter.ai/settings/credits",
};

interface ParsedErrorBody {
  message?: string;
  url?: string;
}

/** Best-effort extraction of `{error:{message,metadata:{remedy_hint}}}` payloads. */
function parseErrorBody(detail: string): ParsedErrorBody {
  try {
    const value: unknown = JSON.parse(detail);
    if (typeof value !== "object" || value === null) return {};
    const root = value as Record<string, unknown>;
    const nested = typeof root.error === "object" && root.error !== null
      ? (root.error as Record<string, unknown>)
      : root;
    const metadata =
      typeof nested.metadata === "object" && nested.metadata !== null
        ? (nested.metadata as Record<string, unknown>)
        : {};
    // Gateways wrap upstream failures as "Provider returned error" + metadata.raw.
    const message = typeof metadata.raw === "string" && metadata.raw !== ""
      ? metadata.raw
      : typeof nested.message === "string" ? nested.message : undefined;
    const hint = typeof metadata.remedy_hint === "string" ? metadata.remedy_hint : undefined;
    const url = /https?:\/\/[^\s"')]+/.exec([message, hint].filter(Boolean).join(" "))?.[0]?.replace(/[.,;]+$/, "");
    return {
      ...(message !== undefined ? { message } : {}),
      ...(url !== undefined ? { url } : {}),
    };
  } catch {
    return {};
  }
}

/**
 * User-facing error text. Billing failures are the one class where the raw
 * provider payload is actively unhelpful: it names an HTTP code but not the
 * fix. Everything else keeps the `<detail> (<kind>)` shape the CLI prints.
 */
export function formatProviderError(
  error: ProviderError,
  context?: { providerId?: string; providerName?: string },
): string {
  const provider = context?.providerName !== undefined && context.providerName !== ""
    ? context.providerName
    : "The provider";
  const parsed = parseErrorBody(error.detail);
  if (error.kind !== "payment_required") {
    const detail = parsed.message ?? error.detail;
    if (error.kind === "auth") {
      if (/no api key configured/i.test(detail)) {
        return provider + " needs an API key. Add one in Settings → Providers, or pick a provider you've already set up. (auth)";
      }
      return provider + " rejected the API key: " + detail + " Update it in Settings → Providers. (auth)";
    }
    if (/support tool use|does not support tools|tools? (?:is|are) not supported/i.test(detail)) {
      return "This model cannot call tools: " + detail + " Pick a model showing the tools icon in the model picker. (" + error.kind + ")";
    }
    return detail + " (" + error.kind + ")";
  }


  const url =
    parsed.url ??
    (context?.providerId !== undefined ? BILLING_URLS[context.providerId as ProviderId] : undefined);
  const status = error.status !== undefined ? " (HTTP " + String(error.status) + ")" : "";
  return (
    "Insufficient credits on " + provider + status + ". " +
    "Pick a model labelled \"(free)\" in the model picker to keep working, or add credits" +
    (url !== undefined ? " at " + url : " to your " + provider + " account") + "."
  );
}

/** Parses `Retry-After` seconds (or ms date) from a header value. */
export function parseRetryAfterMs(value: string | undefined): number | undefined {
  if (!value) return undefined;
  const seconds = Number(value);
  if (Number.isFinite(seconds) && seconds >= 0) return Math.round(seconds * 1000);
  const asDate = Date.parse(value);
  if (Number.isFinite(asDate)) return Math.max(0, asDate - Date.now());
  return undefined;
}

export interface ProviderCapabilities {
  vision: boolean;
  thinking: boolean;
  tools: boolean;
  batch: boolean;
}

export interface ProviderAdapter {
  readonly id: ProviderId;
  readonly displayName: string;
  readonly capabilities: ProviderCapabilities;
  listModels(ctx: ProviderAuthContext): Promise<ModelInfo[]>;
  testConnection(ctx: ProviderAuthContext): Promise<{ ok: boolean; latencyMs: number; error?: string }>;
  stream(
    req: HarnessModelRequest,
    ctx: ProviderAuthContext,
    signal: AbortSignal,
  ): AsyncIterable<ProviderEvent>;
  countTokens?(req: HarnessModelRequest, ctx: ProviderAuthContext): Promise<number>;
}

/** "6m0s", "1h2m", "20ms", "1.5s", "2d": the duration notation OpenAI-style rate-limit headers use. */
export function parseDurationMs(value: string): number | undefined {
  const units: Record<string, number> = { ms: 1, s: 1_000, m: 60_000, h: 3_600_000, d: 86_400_000 };
  let total = 0;
  let matched = false;
  for (const m of value.trim().matchAll(/(\d+(?:\.\d+)?)(ms|s|m|h|d)/g)) {
    total += Number(m[1]) * units[m[2]!]!;
    matched = true;
  }
  return matched ? Math.round(total) : undefined;
}

/**
 * The time a rate limit or quota resets, as the provider stated it:
 *  - `x-ratelimit-reset-requests` / `-tokens` (OpenAI, Groq): a duration from now;
 *  - `anthropic-ratelimit-*-reset`: an RFC 3339 time;
 *  - `x-ratelimit-reset` (OpenRouter): epoch milliseconds (or seconds);
 *  - the body's "Please try again in 6m0s".
 * When several are given the latest wins: a limit that is exhausted waits for its own window, and
 * an earlier reset of a window that still has room would only cause an early retry.
 * Returns undefined when the provider said nothing, so nothing is assumed here.
 */
export function parseResetAt(headers: { get(name: string): string | null }, bodyText: string, now = Date.now()): number | undefined {
  const times: number[] = [];
  for (const name of ["x-ratelimit-reset-requests", "x-ratelimit-reset-tokens"]) {
    const value = headers.get(name);
    if (value === null) continue;
    const ms = parseDurationMs(value) ?? (Number.isFinite(Number(value)) ? Number(value) * 1_000 : undefined);
    if (ms !== undefined) times.push(now + ms);
  }
  for (const name of ["anthropic-ratelimit-requests-reset", "anthropic-ratelimit-tokens-reset", "anthropic-ratelimit-input-tokens-reset", "anthropic-ratelimit-output-tokens-reset"]) {
    const value = headers.get(name);
    const at = value === null ? NaN : Date.parse(value);
    if (Number.isFinite(at)) times.push(at);
  }
  const generic = headers.get("x-ratelimit-reset");
  if (generic !== null && Number.isFinite(Number(generic))) {
    const n = Number(generic);
    // Epoch seconds, epoch milliseconds, or seconds from now.
    times.push(n > 1e12 ? n : n > 1e9 ? n * 1_000 : now + n * 1_000);
  }
  const body = /try again in (\d+(?:\.\d+)?(?:ms|s|m|h|d)(?:\d+(?:\.\d+)?(?:ms|s|m|h|d))*)/i.exec(bodyText)?.[1];
  if (body !== undefined) {
    const ms = parseDurationMs(body);
    if (ms !== undefined) times.push(now + ms);
  }
  const future = times.filter((t) => t > now);
  return future.length === 0 ? undefined : Math.max(...future);
}
