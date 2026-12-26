# Spec 13 — Provider Adapter Layer

Status: draft (Phase 1) | Master prompt: §8 | Owner: `packages/providers/src/`

## Purpose

Translate the canonical message/Block model (spec 1) to and from provider-specific
wire formats, stream events from each provider into a neutral event stream, map
provider errors into typed harness errors, and normalize tool-calling so the agent
loop never specializes on providers.

## Supported providers (v1)

| id | Transport | Streaming | Tool calling | Vision | Notes |
|---|---|---|---|---|---|
| `anthropic` | HTTPS Messages API | SSE | native tool_use | yes | thinking blocks w/ signatures |
| `openai` | HTTPS Chat Completions | SSE | native function calling | yes | |
| `gemini` | HTTPS GenAI `streamGenerateContent` (`alt=sse`) | chunked SSE | `functionDeclarations` | yes | thought parts surfaced as thinking-delta |
| `openrouter` | HTTPS, OpenAI-shaped | SSE | function calling | yes | dynamic model catalog + `$ / 1M` pricing sync |
| `zai` | HTTPS GLM Coding API | SSE | tool streaming normalized to OpenAI shape | some | provider-specific endpoint/headers |
| `openai-compat` | HTTPS | SSE | function calling | varies | for third-party OpenAI-shaped APIs (incl. local) |
| `ollama` | local HTTP | NDJSON | native `tools` (post-0.4) | some | default non-cloud path |

## Data Shapes

```ts
interface ProviderAdapter {                    // unified contract (master §8.1)
  id: string;              // "anthropic"|"openai"|"gemini"|"openrouter"|"zai"|"ollama"|"openai-compat"
  displayName: string;
  listModels(ctx: ProviderAuthContext): Promise<ModelInfo[]>;
  testConnection(ctx: ProviderAuthContext): Promise<{ ok: boolean; latencyMs: number; error?: string }>;
  stream(req: HarnessModelRequest, ctx: ProviderAuthContext, signal: AbortSignal): AsyncIterable<ProviderEvent>;
  countTokens?(req: HarnessModelRequest, ctx: ProviderAuthContext): Promise<number>;  // optional real count
  capabilities: { vision: boolean; thinking: boolean; tools: boolean; batch: boolean };
}
// ModelInfo + HarnessModelRequest + ProviderEvent defined in packages/shared (canonical,provider-neutral)
type ProviderEvent =
  | { type: "text-delta"; text: string }
  | { type: "thinking-delta"; text: string; signature?: string }
  | { type: "tool-call"; id: string; name: string; argsDelta: string }
  | { type: "usage"; inputTokens: number; outputTokens: number }
  | { type: "finish"; reason: "stop"|"tool_use"|"length"|"aborted" }
  | { type: "error"; error: ProviderError };

type ProviderErrorKind = "auth" | "rate_limit" | "overloaded" | "context_overflow"
  | "invalid_request" | "network" | "aborted" | "unknown";
interface ProviderError { kind: ProviderErrorKind; status?: number; retryAfterMs?: number; detail: string; }
```

## Execution Flow — error mapping → loop behavior

| kind | Loop behavior (spec 1) |
|---|---|
| `rate_limit` / `overloaded` | auto-retry: exponential backoff w/ jitter, respecting `retryAfterMs`; max 4 attempts (~1m); emits turn event `provider.retry` |
| `context_overflow` | triggers compaction flow (spec 9) then ONE re-stream attempt |
| `auth` | hard fail turn w/ user-facing setup hint (`/model` or key entry) — no auto retry |
| `network` | retry 2× with 1s/4s backoff; then fail turn (cancel synthetic blocks inline) |
| `aborted` | normal cancellation flow, not an error |

## Tool-calling normalization

- OpenAI: accumulate `tool_calls[].function.arguments` string deltas per index → at
  finish, JSON.parse each → canonical `tool_use` blocks (ids from provider or synth).
- Anthropic: `input_json_delta` partial JSON accumulation per `content_block`.
- Ollama `<0.4`/text-mode models: **JSON-tool-extraction fallback** — a strict,
  original extraction prompt instructs the model to wrap tool calls in a fenced
  ```json block; the adapter parses, validates against schema, and re-issues as
  tool_use events; malformed → dropped with a retry-once re-prompt correction.
- Providers that emit **no** tool support: tool schemas stripped from the request;
  tools requiring mutation explain themselves in descriptions ("cannot execute; report intent").

## Model listing & capability discovery

- Static catalog file `models.json`(original authorship, values from public model cards) —
  `{ provider, model, contextWindow, maxOutput, supportsVision, supportsTools, thinking }`.
- User config (`/model`, settings) may override contextWindow for fine-tuned variants.
- Listing endpoint merges catalog + config-only custom entries. Static catalog for all
  providers in v1 EXCEPT `openrouter` (key configured → dynamic catalog + pricing sync via
  its public API) and `ollama` (auto-discovery via `/api/tags` on `localhost:11434`).
  `testConnection` uses a cheap authenticated endpoint per provider (e.g. `/v1/models`).
  Documented decision: every other provider works key-less/bundle-free, no live probing.

## Edge Cases & Failure Modes

- Mixed thinking formats → harness stores thinking text; signatures preserved verbatim
  when returned to the SAME provider, stripped when replayed to a different provider.
- Provider sends `finish` without usage → usage synthesized from estimator + warning.
- Duplicate stream `finish` events → idempotent (first wins).
- Malformed SSE (keep-alive comments) → tolerated per spec.
- Overlong single delta chunk (>1 MB) → guard rejects with error event.
- Abort mid-stream → adapter MUST emit `{ finish, "aborted" }` exactly once;
  the loop completes history with cancelled tool_result blocks (invariant from spec 1).

## Authorized Sources

- Public API documentation: Anthropic Messages API, OpenAI Chat Completions + function calling, Ollama HTTP API — summarized into canonical shapes here (no proprietary bundle content).
- Master prompt §8 provider requirements (design).
