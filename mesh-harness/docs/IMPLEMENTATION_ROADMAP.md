# Implementation roadmap

Follows the master product prompt (phases 0–8). This file records what is **done and tested**, what
is partial and what has not been started. Nothing here is claimed without a test or a measurement.

## Phase 0 — Baseline (2026-11-09, commit `6cd0736`)

| Check | Result |
|---|---|
| build, typecheck (server, harness), lint | clean |
| providers / harness tests | 113 / 276 pass |
| server tests | 286 pass (the last clean run before Phase 1) |
| security suite | 66 pass |
| `shared` and `web` workspaces | have no unit tests (`web` is covered by the Playwright E2E suite, not run here) |

A baseline run that overlapped with in-progress Phase 1 edits showed 22 failed server test files.
The cause was one broken regular expression in the new `model-pool.ts` code, since fixed; it was
not a defect in the baseline.

Confirmed defects the roadmap addresses (from reading the code):

1. Every prompt, even "hi", waited for agent preparation, ran the full ranking and sent the tool list.
2. A model was tested twice with real prompts: once by the pool (`verifyGroups`) and once by the
   connection proof (`connect.ts`).
3. Only token counts were recorded, and only when reported; failed calls and the model the router
   fell back from left no record.
4. Each step re-sends the whole retained history (phase 2).
5. CLI-HEADLESS re-sends the whole transcript per step (phase 2).
6. No structured task handoff exists; fallback re-sends the conversation to the next model (phase 2/3).
7. Quota reset times are assumed (next midnight UTC) for every provider (phase 3).

## Phase 1 — Instrumentation and performance stabilisation: DONE (this commit)

- **Fast path for conversation** (`router/rate.ts` `isConversation`, `router/models.ts`): a greeting,
  thanks or "who are you" does not wait for agent preparation, does not scan agents, gets no task
  brief and is sent with no tools. Deliberately strict: anything naming code, files or an action
  takes the normal path. Tested: 7 small-talk phrases accepted, 7 work phrases rejected, and an
  end-to-end greeting that shows 0 agent scans and an empty tool list.
- **One test per model, not two** (`model-pool.ts`, `router/connect.ts`): a connection proof is
  recorded as that model's pool test (`recordProof`), and automatic pool tests are off unless the
  user turned them on (`autoVerifyChosen`).
- **Invocation ledger** (`harness/src/loop/invocation-ledger.ts`, table `invocations`,
  `GET /api/invocations`): one row per model invocation, including failed ones. A router fallback is
  two rows (the failed model, then the one that answered). Records provider/app, model, whether the
  model was reported or only requested, transport, time to first output, duration, tokens as
  reported, THE-VEL's own input estimate, and the error. Unknown token counts are stored as NULL,
  never zero. Tested.

Not yet done from the Phase 1 list: startup timing measurements, and making the non-blocking
startup measurable (see "Measurements" below).

### Measurements

Not yet taken. The master prompt's targets (cached startup p95 < 3 s, router decision p95 < 100 ms)
are **unverified**; a benchmark script is the next Phase 1 item.

## Phase 2 — Context management and handoff: PARTLY DONE (this commit)

Done and tested (details and limits in `docs/CONTEXT_HANDOFF.md`):

- Old tool output is aged to an excerpt in each request; the stored history is untouched and every
  tool call keeps its result. Simulated 30-step job: 611 345 → 218 288 input tokens (35.7%).
- The token estimate is calibrated from the provider's reported input tokens (clamped 0.5–2).
- A structured, versioned task handoff is built from the real tool record, saved (`handoffs` table,
  `GET /api/handoffs`) and put in front of the next model, both in the agent loop's fallback and in
  the Universal Router's. Tested with two fake models: the first writes a file then hits a 429; the
  second is told, and the file is written once.

Not done: model-specific tokenizers, git state in the handoff, a 65–75% default context target,
incremental sending for stateless CLIs, a persistent OpenCode session, a handoff view in the UI.

## Phase 3 — Quota-aware routing: PARTLY DONE (this commit)

Done and tested (details and limits in `docs/QUOTA_AND_ROUTING.md`):

- Failures are classified from status, structured kind and reset headers into BUSY, RATE_LIMITED,
  QUOTA_EXHAUSTED, BILLING_REQUIRED, AUTH, CAPABILITY_MISMATCH and CONTEXT_LIMIT. A request too big
  for a model no longer rests a healthy model (it used to for 10 minutes); billing is no longer
  called a quota.
- Reset times are read from provider headers and bodies (OpenAI/Groq, Anthropic, OpenRouter, "try
  again in…"); when not given they are marked assumed, with documented midnights for OpenRouter
  (UTC) and Google (Pacific) and one hour for unknown providers.
- Model-level vs account-level limits; repeated failures wait twice as long (max 30 min);
  every model is tried at most once per prompt.
- Spend controls (`GET/PUT /api/router/limits`): paid use off by default, local-only, token limits
  per task and per day. Token-based only: no money limit (no price table).
- Every model left out of a ranking has a recorded reason, and the "no model can take this"
  message lists them.

Not done: money caps, a retry-count setting, other providers' reset headers, the new states and
limits in the UI, and the loop-level fallback for non-router providers keeps its simpler classifier.

## Phases 4–8 — not started
3. Quota-aware routing (provider-specific resets, model vs account quota, spend limits).
4. Task classifier, capability detection, decomposition, ranking from benchmark data.
5. Agent integrations (persistent OpenCode session, MCP worker bridge, Freebuff, adapter SDK).
6. Benchmark engine (SWE-bench Verified, Terminal-Bench, internal suite).
7. Safety and reliability (worktree isolation, sandboxing, prompt-injection and MCP trust tests).
8. Product readiness (packaging, onboarding, migrations, docs).

## Known limitations

- Greeting detection is rule-based and English-only.
- The invocation ledger is not shown in the UI yet; it is available over the API.
- The existing per-session `usage` table is unchanged and still only holds reported counts.
