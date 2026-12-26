# Model benchmarking prompts

Two versions of the same instructions: a short one to paste, and the full one with every rule.
Both describe what THE-VEL's model pool (`packages/server/src/model-pool.ts`) does.

---

## Concise prompt

> Build token-efficient model benchmarking into the harness.
>
> 1. **Find what the user can use, per app, before testing.** List each connected app's models
>    (listing is free). Mark each model free, included with the app's sign-in, paid, or price
>    unknown. Call it free only with a reason (local runtime, "free" in the name, the app's own
>    zero price). A zero price from a provider the user configured is unknown, not free.
> 2. **Free first.** If an app has no paid or subscription models that work, test and use its
>    free models only. Paid and unknown-price models stay unused until the user allows a paid
>    check and one tiny paid test passes.
> 3. **Score without tokens first:** price, context, tools, reasoning and release date from the
>    list; a tier from the name (lite/mini/flash = fast, pro/opus/thinking = strong); priors
>    from `model-benchmarks.json`; quota and access problems from real failures; and, over
>    time, outcomes of real work.
> 4. **Test each model once and store it.** One tiny prompt per quota group (the cheapest model
>    in it), through the lightest headless mode, short output, one retry at most, a timeout.
>    Record the time and the token cost. Never test hundreds of models: the rest are tested on
>    first real use. Retest only when the model or the app's version changes.
> 5. **Daily budget:** a maximum number of tests per app per day, shown with tokens spent.
> 6. **Keep watching.** Re-list every app every 15 minutes (free). New models, removed models,
>    app updates and newly paid models are noticed and logged; new ones get priors at once and
>    a test when first needed.
> 7. **Time-window apps** (for example one free hour a day, starting at the first prompt): while
>    the window is unused or open, route to that model first; when the time is used up, set it
>    aside until the reset and move to the next model.
> 8. **Show it all** in Settings → Universal Router: each model's state (processing, tested,
>    priors only, failed, paid not tested, excluded) with the reason, the cost of each test, the
>    paid status per app, the budget and the window time left.

---

## Detailed prompt

### Goal

Every model the harness can reach gets a score, tested at most once and remembered, kept up
to date as apps and subscriptions change, with as few tokens as possible.

### 1. What the user can use (before any test)

For each app the harness can send prompts to (CLI agents over ACP or headless mode, local
runtimes):

- **List models with the app's own command or endpoint.** It costs nothing. Read every
  field it gives: price, context window, tool calling, reasoning, variants (thinking levels),
  vision, release date, status. Skip models that can't produce text (image, video, speech,
  embeddings).
- **Access class per model:**
  - `free`: a local runtime (Ollama, LM Studio, llama.cpp), "free" in the id or name, or a
    zero price from the app's own catalogue.
  - `login`: comes with the app's sign-in (the app lists only what the account can use).
  - `paid`: has a price.
  - `unknown`: no price given, for example a provider the user configured by hand. Treat it as
    possibly billed.
- **Paid status per app:** `none listed`, `listed, not tested`, `working`, `not working`.
- **Apps with no list command** (they run whatever their own settings choose) get one entry,
  "the model its own settings pick", with access unknown.

### 2. Free first

- If an app has no paid or subscription models that work, the harness **tests and uses only
  its free (and sign-in) models**.
- Paid and unknown-price models are **never tested without the user's OK**, because a test is
  billed. "Check paid access" (with a confirmation) tests the cheapest paid model once per
  provider. Only if that works, and the user allowed paid use, do paid models enter routing.
- If the user starts paying later, the next listing shows the newly paid models and logs it;
  they stay unused until the paid check.

### 3. Scores with no tokens

In this order of trust as data grows:

1. Live outcomes of real work (tests passed, reviewer accepted, retries, latency): the main
   source over time, since those tokens are spent anyway.
2. The app's model metadata (above).
3. A tier from the name: `lite`, `mini`, `nano`, `flash`, `haiku`, `low` → fast;
   `pro`, `opus`, `ultra`, `thinking`, very large sizes → strong; otherwise balanced.
4. Priors from `model-benchmarks.json`, each with its source and date, filled from public
   benchmark data files the user downloads. Never scraped, never invented; unknown models get
   a neutral prior with low confidence.
5. Errors seen in real use (quota reached, no access, model not found).

### 4. Test once, store, retest only on change

- **One test per quota group** (models sharing an account limit), using its cheapest model:
  this proves the login works for the whole group. Never test every model in a large list.
- **Lightest path:** the app's headless mode with no tools or plan mode, a one-line prompt
  ("Reply with exactly the word PONG"), small output, one retry at most, a timeout. Agent CLIs
  add their own system prompt and tool definitions to every call, so measure the real cost:
  read the token usage from the app's output and store it.
- **Store per model:** result, time taken, input and output tokens, date, and the app version
  it ran on. Keep it in one file (here `~/.harness/model-pool.json`), written atomically.
- **Untested models** are scored from metadata, name and priors, and tested on their first
  real use.
- **Retest** only when the app updates or the model changes, or when the user presses Test.

### 5. Budget

- A setting: maximum tests per app per day (default 3), and whether to test one model per new
  quota group by itself.
- Count tests and tokens per app per day, and show them.
- When the budget is used up, say so on the model and wait for the next day.

### 6. Watch for changes

- Re-list every app at start and every 15 minutes, plus a "Check for new models" button.
- Log changes: models found, new models, models no longer listed (excluded), models back,
  paid models appearing, app version changes (which allow one more test per group).

### 7. Time-window apps

Some apps give free use as a time window per day that starts with the first prompt (for
example Freebuff: one hour a day, as reported by the user).

- The window is a per-app setting (minutes per day, 0 = none), with a default from the app
  registry where known.
- **While the window is unused or open, that app's models are routed first** for every role
  they can serve. Use it before anything else, since unused time is lost.
- The first real prompt starts the countdown. When the time is used up, the app's models are
  set aside until local midnight, and the next model takes over at once.
- A new day resets the window.
- An app that can't take prompts from the harness (GUI only) can't be routed to, so its window
  only applies once it has a CLI, local server or MCP worker connection.

### 8. Show it

In Settings → Universal Router, "Models from your agents":

- Per app: version, number of models, paid status ("free / sign-in only", "paid listed,
  unused", "paid in use"), tests and tokens used today, the daily window and its minutes left,
  "Check paid access", "Check for new models".
- Per model: name and id, access, tier, context, tools, and its state with the reason:
  `processing`, `tested`, `priors only` (with which test proved its login), `failed`,
  `paid (not tested)`, `excluded`. Tested models show their time and token cost. A Test
  button runs one test inside the budget.
- A filter: usable now, tested, free, paid, all.
- The change log.

### 9. Verify before finishing

- Unit tests with stand-in apps: tiers, usage parsing, free/unknown/paid rules, one test per
  group, paid gating, a failed paid test, change detection, the budget, the daily window
  (spent first, set aside at the limit, reset next day) and the router putting a window model
  first.
- A real run on the machine: list every app, run one test per quota group within the budget,
  and record each result with its token cost in `docs/VERIFICATION_REPORT.md`.
