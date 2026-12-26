# Providers

The provider layer turns a canonical request into a vendor HTTP call and turns the vendor's stream
back into a small, provider-neutral event stream. Everything above it — the agent loop, tools,
permissions, persistence, SSE, UI — is provider-agnostic.

Code: `packages/providers/src/`.

## 1. The contract

```ts
interface ProviderAdapter {
  readonly id: ProviderId;
  readonly displayName: string;
  readonly capabilities: { vision: boolean; thinking: boolean; tools: boolean; batch: boolean };

  stream(
    request: HarnessModelRequest,
    auth: ProviderAuthContext,
    signal: AbortSignal,
  ): AsyncIterable<ProviderEvent>;

  listModels?(auth: ProviderAuthContext): Promise<ModelInfo[]>;
  testConnection(auth: ProviderAuthContext): Promise<TestResult>;
}
```

`ProviderEvent` is the only thing the engine understands:

| Event | Meaning |
|---|---|
| `text-delta` | Incremental assistant text. |
| `thinking-delta` | Reasoning text plus an optional opaque signature. |
| `tool-call` | `id`, `name`, and an `argsDelta` JSON fragment. |
| `usage` | Input/output token counts. |
| `finish` | `stop`, `tool_use`, `length`, or `aborted`. |
| `error` | Classified error: `auth`, `rate_limit`, `overloaded`, `context_overflow`, `invalid_request`, `network`, `aborted`, `unknown`. |

`HarnessModelRequest` carries the model id, optional system prompt, canonical messages (parts), tool
schemas, `maxTokens`, `temperature`, stop sequences, and free-form metadata.

`ProviderAuthContext` exposes `getSecret(keyId)`, an optional `baseUrlOverride`, and optional
`extraHeaders`. The secret callback is resolved at request time and is never cached by the adapter.

## 2. Built-in adapters

| id | Display name | Endpoint | Secret key id | Notes |
|---|---|---|---|---|
| `anthropic` | Anthropic | `https://api.anthropic.com/v1` | `provider:anthropic` | Messages API, `anthropic-version: 2023-06-01`, thinking signatures preserved. |
| `openai` | OpenAI | `https://api.openai.com/v1` | `provider:openai` | `chat/completions`, SSE deltas, assembled `tool_calls`. |
| `gemini` | Google Gemini | `https://generativelanguage.googleapis.com/v1beta` | `provider:gemini` | `streamGenerateContent?alt=sse`, `contents`/`functionCall`. Key sent as a query parameter (Google's API shape). |
| `openrouter` | OpenRouter | `https://openrouter.ai/api/v1` | `provider:openrouter` | OpenAI-compatible; live `/models` discovery. |
| `zai` | Z.ai (GLM) | `https://api.z.ai/api/coding/paas/v4` | `provider:zai` | OpenAI-compatible; base URL override supported. |
| `ollama` | Ollama (local) | `http://localhost:11434` | none | `/api/tags` discovery; no key required. |
| `openai-compat` | per-profile | profile `baseUrl` | profile `apiKeyRef` | Instantiated per custom profile, not globally registered. |

`createDefaultRegistry()` registers every adapter except `openai-compat`. Custom profiles are built
on demand from settings and keyed by their profile name.

Capabilities are advisory: the UI and catalog use them to hide model/feature combinations that cannot
work, but the engine always sends the tools it has.

## 3. Model catalog

`models.json` is an original compilation from public documentation. Each entry has:

```ts
{
  provider: "anthropic" | "openai" | …,
  id: "claude-…" | "gpt-…" | …,
  displayName?: string,
  contextWindow: number,      // tokens; 0 = unknown
  maxOutputTokens: number,
  supportsVision: boolean,
  supportsTools: boolean,
  supportsThinking: boolean,
  inputCostPerMTok?: number,  // USD per 1M tokens
  outputCostPerMTok?: number,
  source: "catalog" | "discovered" | "config"
}
```

`ProviderRegistry` merges in this order (later wins):

1. Static catalog (`models.json`).
2. Live discovery (`ollama` `/api/tags`, `openrouter` `/models`).
3. Config overrides supplied by the caller.

The server exposes the merged list at `GET /api/catalog` and per-provider models at
`GET /api/providers`. The UI uses these routes; it never imports the catalog directly.

## 4. Secrets

Keys live in the vault, addressed by `provider:<id>`. The adapter asks the vault through
`auth.getSecret(keyId)` on each request. Consequences:

- Keys are never written to SQLite, the transcript, SSE payloads, or logs.
- The browser receives only hints (`sk-…abcd`), never the value.
- Rotating a key takes effect on the next request; no restart.
- `provider:<id>` is also the default reference for custom profiles, but a profile may name any
  `apiKeyRef`.

In the UI: **Settings → Providers → paste key → Save**. By API:

```bash
curl -X POST http://localhost:4747/api/vault/keys \
  -H "Content-Type: application/json" \
  -d '{"keyId":"provider:openai","value":"sk-..."}'
```

`GET /api/providers` reports `connected` when a key hint exists (or the provider is keyless),
`unconfigured` otherwise, and `error` after a failed test. `POST /api/providers/:id/test` performs a
cheap authenticated request (`/models` for most, a one-token completion where needed) and returns
latency plus a redacted error.

## 5. Custom OpenAI-compatible profiles

Any endpoint that implements `POST /chat/completions` and `GET /models` can be used without writing
an adapter. Declare it in `.harness/settings.json` (user or project scope):

```json
{
  "customProviders": {
    "my-gateway": {
      "displayName": "Internal gateway",
      "baseUrl": "https://llm.internal.example/v1",
      "apiKeyEnv": "provider:my-gateway",
      "headers": { "X-Team": "platform" },
      "models": [
        {
          "id": "my-model",
          "contextWindow": 128000,
          "maxOutputTokens": 8192,
          "supportsTools": true,
          "supportsVision": false,
          "supportsThinking": false
        }
      ]
    }
  }
}
```

Notes:

- The key id (`apiKeyEnv`) is a **vault key id**, not an OS environment variable name. Store the value
  with the vault API under that id.
- `headers` are merged into every request. Do not put secrets here; use the vault reference instead.
- Model capabilities come from the first entry in `models`. `id: "*"` in requests is accepted by the
  runtime and mapped to the profile's model.
- The profile name becomes the provider id in `POST /api/sessions` and in `/model` switches.

A model server on your own machine (llama.cpp, Ollama, LM Studio, vLLM) is this same block; `thevel local` writes it and
stores the key in the OS keyring for you — see §11.

## 6. Adding a first-class adapter

1. Implement `ProviderAdapter` in `packages/providers/src/adapters/<name>.ts`.
2. Translate canonical messages into the vendor request. Reuse `openai-style.ts` if the vendor is
   OpenAI-compatible; reuse `normalize-tools.ts` for tool schemas.
3. Parse the response as a stream. Emit `text-delta`, `thinking-delta`, `tool-call`, `usage`,
   `finish`, and `error`. Never throw for a normal API error — yield an `error` event with a
   classified kind.
4. Add the id to `PROVIDER_IDS` in `types.ts`, the adapter to `createDefaultRegistry()` in
   `index.ts`, and catalog entries to `models.json`.
5. Add the vault key id and any base-URL override support.
6. Add contract tests: streaming text, multi-turn tool round-trip, auth failure, rate-limit mapping,
   abort, and discovery (if applicable). Tests must not hit the network; use a local HTTP fixture.
7. Document it in the table above.

### Tool-call normalization

Vendors disagree on tool calling. The layer handles:

- Anthropic `tool_use` content blocks with `input` JSON and matching `tool_result` blocks.
- OpenAI-style `delta.tool_calls` fragments, where `id`, `function.name`, and `arguments` arrive in
  separate chunks. Fragments are buffered per index and emitted once complete.
- Gemini `functionCall` parts; the adapter synthesizes stable tool-use ids and remembers the
  id → name mapping so `functionResponse` can be built on the next turn.
- Text-only models: `json-tool-fallback.ts` recognizes a JSON object with `name`/`arguments` (or a
  fenced block) and converts it to a tool call when no native tool call arrives.

Tool results are always paired with their call id. The turn executor refuses to send a request with
an unresolved tool call.

## 7. Errors, retries, and aborts

`classifyProviderStatus()` maps HTTP codes, and `classifyProviderBody()` refines them using body
keywords such as `context_length_exceeded`, `rate limit`, and `overloaded`. The engine:

- Surfaces `auth` / `invalid_request` immediately (no retry).
- Retries `rate_limit`, `overloaded`, and `network` with exponential backoff, honoring
  `Retry-After`.
- Converts `context_overflow` into a compaction attempt before retrying.
- Treats `aborted` as a normal user cancellation, persisting the partial turn.

Adapters must attach the request's `AbortSignal` to `fetch` and stop yielding once aborted.

## 8. Testing without a real provider

Tests use `MockProvider` from `packages/test-support`, which replays a script of steps. It isn't part
of the app: nothing outside the tests may import that package, and the app's own provider list never
includes it. Tests add it with `registry.register(new MockProvider({ scripts }))`, or `testRegistry()`.
This is how the contract, SSE, security and browser tests run without credits or network access. The
CLI gate test instead runs the real CLI against a small OpenAI-format server on this machine.

## 9. Provider checklist

- [ ] Key stored under `provider:<id>`; no plaintext in settings or logs.
- [ ] Streaming implemented with abort support.
- [ ] Tool calls assembled and paired with results.
- [ ] Usage emitted when the vendor reports it.
- [ ] Errors classified, redacted, and retryable where appropriate.
- [ ] Catalog entries include context window, max output, and capabilities.
- [ ] Tests cover text, tools, auth failure, rate limit, and abort.

## 10. Imported OpenCode gateways

`.opencode/opencode.json` (OpenCode format, from `https://opencode.ai/docs/providers/`)
declares 16 providers: anthropic, openai, google, openrouter, zai, deepseek, groq,
xai, moonshot, minimax, cerebras, nvidia, ollama, lmstudio, llama.cpp and
opencode-zen. Harness Studio compiles six of them as native adapters
(`anthropic`, `openai`, `gemini`, `openrouter`, `zai`, `ollama`) and maps the rest
to the `openai-compat` adapter through `.harness/settings.json → customProviders`
(google, deepseek, groq, xai, moonshot, minimax, cerebras, nvidia, lmstudio,
llama.cpp, opencode-zen).

Live import rules:

- With a vault key (`provider:<id>`) present — or for a loopback `baseUrl` —
  `listModels()` calls `GET {baseUrl}/models` and imports the result.
  `GET /api/providers` caches that list for 5 minutes and imports providers in
  parallel.
- Zero price on both sides, or `free: true`, appends a single ` (free)` suffix
  (`freeLabel`, `packages/providers/src/free-label.ts`). Unreachable providers
  fall back to `models.json` (or the `<provider>/*` placeholder) — never to
  invented models.
- `resolveProvider` in the session manager also falls back to
  `adapter.listModels()` when the static catalog has no entry for a provider
  (this is how live-only gateways resolve).
- Tests use a stand-in from `packages/test-support`. It is not part of the app.

Billing failures (`402`, `insufficient_quota`, "insufficient credits") are
classified as `payment_required`. The agent loop replaces the raw provider JSON
with an actionable message via `formatProviderError`
(`packages/providers/src/types.ts`): it names the provider, points at the billing
page, and suggests picking a model labelled `(free)`. Routers such as
`openrouter/auto` are never labelled `(free)` — they bill at the routed model's
price, so a zero-credit account fails on them.

## 11. Local LLM servers (`thevel local`)

A model you run yourself — llama.cpp's `llama-server`, Ollama, LM Studio, vLLM, anything that
speaks the OpenAI wire format — is a custom profile with two extra conveniences: the profile is
written for you, and the API key goes to the OS keyring instead of the settings file.

```bash
thevel local --base-url http://127.0.0.1:11434/v1 \
             --model qwen3-4b \
             --api-key mesh-local-key \
             --context-window 16384 \
             --json
```

What it does, in order:

1. Normalises the URL (`http://host:11434` becomes `http://host:11434/v1`; a trailing `/` is dropped).
2. Calls `GET {baseUrl}/models` with the key. A non-2xx answer is a hard error that quotes the
   server's body, so a wrong key reads as `401 … the server rejected the key` rather than a
   mystery later.
3. Resolves `--model` against the ids the server actually lists. A name it does not serve fails with
   the available ids in the message. Omitting `--model` takes the first id.
4. Writes `customProviders.<name>` to `~/.harness/settings.json` through a temporary file and a
   rename, so an interrupted run cannot leave a half-written settings file.
5. Stores the key under service `HarnessStudio`, account `provider:<name>` — the same id the
   adapter reads through `apiKeyRef`.

Flags: `--name` (default `local`), `--json` (machine-readable result), `--clear` (remove the profile
and delete the key). `thevel local --help` prints the same list.

The written profile:

```json
{
  "customProviders": {
    "local": {
      "displayName": "Local LLM",
      "baseUrl": "http://127.0.0.1:11434/v1",
      "apiKeyEnv": "provider:local",
      "models": [
        {
          "id": "qwen3-4b",
          "contextWindow": 16384,
          "supportsTools": true,
          "supportsVision": false,
          "supportsThinking": false
        }
      ],
      "extraBody": { "chat_template_kwargs": { "enable_thinking": false } }
    }
  }
}
```

`extraBody` is merged into every `/chat/completions` request body (see `openai-compat.ts`). The
Qwen3 default is to spend the first few hundred tokens on a reasoning trace; `enable_thinking:
false` removes it. Other servers ignore the field, so the profile stays portable. Set
`--context-window` to what the server was actually started with (`-c` in llama.cpp, `num_ctx` in
Ollama): the harness budgets prompts against this number, and a profile that overstates it will
be truncated server-side.

### Connecting a model that another device announced

`thevel local-auto` reads the same operation from a JSON descriptor on stdin. Mesh-Compute calls
this when a peer announces a model server over the LAN, so no human edits JSON:

```bash
echo '{"provider":"local","base_url":"http://192.168.43.34:11434/v1","model":"qwen3-4b",
       "api_key":"mesh-local-key","context_window":16384}' | thevel local-auto --json
```

Accepted keys, with either spelling: `provider`/`name` (default `local`), `base_url`/`baseUrl`
(required), `model`, `api_key`/`apiKey`, `context_window`/`contextWindow`, `json`. It validates
exactly as `local` does — a descriptor that names a model the server does not serve fails, it does
not silently pick another.

### Verifying it end to end

```bash
thevel -p "Reply with exactly: OK" --provider local --model qwen3-4b
```

The CLI adds roughly 9k tokens of system prompt, so on a CPU-only machine expect the prefill to
dominate: at ~35 tok/s that is several minutes before the first output token. That is a property
of the hardware, not of the adapter. Use a GPU server, a smaller system prompt, or a larger
`--context-window` with room to spare if latency matters.

If the answer contains `reasoning_content`, the server is running with thinking on — check that
`extraBody` survived the settings rewrite and that the server honours `chat_template_kwargs`.

See `docs/local-llm.md` for the full walkthrough, including starting `llama-server` and pointing
Harness Studio's web app at the same endpoint.
