# Quota and availability (Phase 3)

How THE-VEL decides a model can't answer, how long it waits, whose limit it is, and what the
user can cap. Code: `packages/server/src/router/availability.ts`, `models.ts`, `router.ts`,
`settings.ts`; reset times are read in `packages/providers/src/types.ts` (`parseResetAt`).

## 1. States

| State | Means | Rests | Waits until |
|---|---|---|---|
| `BUSY` | 5xx, overloaded, timeout, dropped connection | the model | the provider's time, else 1–2 min, **doubling** on each repeat (max 30 min) |
| `RATE_LIMITED` | 429, per-minute caps | the model | reset header / `Retry-After` / "try again in…", else 1 min (assumed), doubling on repeat |
| `QUOTA_EXHAUSTED` | a daily or monthly allowance is used up | model or account (§3) | the provider's time; else the provider's documented midnight (assumed); else 1 h |
| `BILLING_REQUIRED` | 402, "add credits", "payment method", billing limit | the whole provider | 6 h (the user has to act) |
| `AUTH` | 401, 403, "not logged in" | the whole provider | 30 min |
| `CAPABILITY_MISMATCH` | 403 that names the model: this account can't use it | the model | 6 h |
| `CONTEXT_LIMIT` | the request is too big for this model | **nothing** | — the next model with room takes the step |

Not every state in the master prompt exists: `DEGRADED`, `CONNECTION_FAILED` and `UNKNOWN` are not
separate states (a dropped connection is `BUSY`; an unrecognised error is a plain failure with a
10-minute rest that doubles on repeat, and is not called a quota event).

Decided only from an HTTP status, the error kind an adapter set from the response, reset headers,
or wording providers document. Never from what a model wrote.

## 2. Reset times: read, or marked assumed

Every wait carries `basis`: `provider` (a header or the body gave the time) or `assumed`.
Shown in the app as "(assumed)".

Read from the response (`parseResetAt`):

- OpenAI / Groq: `x-ratelimit-reset-requests`, `x-ratelimit-reset-tokens` (durations such as `6m0s`);
- Anthropic: `anthropic-ratelimit-*-reset` (RFC 3339 times);
- OpenRouter: `x-ratelimit-reset` (epoch ms or s);
- the body: "Please try again in 6m0s", Google's `retryDelay`; and `Retry-After`.

When several are given, the latest wins (an exhausted window waits for its own reset).

Assumed, when the provider gave nothing: a **daily** allowance resets at midnight UTC for
OpenRouter, midnight Pacific for Google/Gemini, and in one hour for any other provider (looked at
again soon, not hidden for a day). The midnight rules are from the providers' public documentation,
not verified against a live account here, and are off by an hour across a daylight-saving change.

## 3. Whose limit: model or account

- `BILLING_REQUIRED`, `AUTH`: the account's. The whole provider rests (`provider/*`).
- `QUOTA_EXHAUSTED` says its owner when the text does ("per-model" → the model; "free-models-per-day",
  "account", "billing" → the account).
- Owner not named: it is taken as **this model's** limit, so other models of the provider stay usable.
  If a **second, different model** of the same provider runs out within ten minutes, the whole
  provider rests, so the rest are not tried one by one to find out. That costs one extra failed call.

## 4. No endless retries

- Each model is tried **once** per prompt; a failed one rests and the next takes the same step.
  The number of calls is bounded by the number of models (tested: 3 always-busy models → 3 calls).
- Inside one model call, the harness loop retries a transient error at most 3 times, and only
  before any output (`providerRetries`, `agent-loop.ts`).
- Repeated failures without a provider time wait twice as long each time; a time the provider
  gave is never stretched; an answer clears the count.

## 5. What the user can cap (`GET/PUT /api/router/limits`)

| Setting | Default | Effect |
|---|---|---|
| `allowPaid` | **off** | Paid models are used only when on. THE-VEL never spends money on its own. |
| `localOnly` | off | Only models on this machine. Remote API models and all CLI agents (they reach the cloud) are left out. |
| `maxTokensPerTask` | none | Stops the task before the next call once reported input + output tokens reach it. |
| `maxTokensPerDay` | none | Stops all routed work for the day (local midnight), from the invocation ledger. |

Tokens only. There is **no money limit**: there is no price table in THE-VEL, and a limit built
on guessed prices would be a made-up number. A call whose tokens weren't reported counts as
unknown, not zero: the stop message says how many such calls are not counted.

## 6. Saying why nothing could take the task

`rank()` keeps the reason for every model it left out, grouped: no tool calling, local-only mode,
paid and paid use off, resting until a time (with its state), not connected, would edit files itself
and direct access is off. When no model can take a step, the message lists those plus what rested
during this prompt. When every model refused the request as too large, the message says so in words
the harness loop recognises, so it can shrink the request and try again.

## 7. Tested (`quota-routing.test.ts`, `reset-hints.test.ts`)

401, 403 (with and without a model named), 402, 429 with a reset time / Retry-After / neither,
daily quotas for OpenRouter, Gemini and an unknown provider, 500, 503, 408 and a network timeout,
context-limit wording and a per-minute "request too large" that stays a rate limit; header and
body reset parsing; doubling and clearing of waits; and through real sessions: context limit
rests nothing, no credit rests the provider, per-model vs unnamed limits, always-busy not looped
on, paid off/on, local-only, per-task and daily token stops, and the limits endpoint.

## 8. Not done

- No money cap, and no per-task retry cap setting (the bound is fixed as above).
- Reset parsing covers the headers named above; other providers' headers are not read.
- The CLI-agent path classifies agent error text only; agents rarely give reset times.
- The loop-level fallback for non-router providers (`harness/src/routing/faults.ts`) still has its
  own, simpler classification.
- The new states and `limits` are not shown in the UI yet (API only).
- Provider-specific midnight rules for providers other than OpenRouter and Google are not added.
