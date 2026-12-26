# THE-VEL: the real report

Written 2026-11-07. This report replaces the earlier `report.md`, which described the project
mainly from my own test scripts. This one is built from three sources:

1. **What you used and saw** in the app.
2. **THE-VEL's own records** of your sessions: the database `~/.harness/data/harness.db`, with
   12 sessions, their messages, tool calls, permissions and token rows.
3. **What is actually on disk** in your project folder `C:\Users\sb791\THE-VEL Projects`.

Times are India time (IST). The database stores UTC, and IST is 5 h 30 min ahead.

---

## 1. The honest bottom line

- **End to end, for you, it does not work.** From the start until now, no request you gave the
  Universal Router was completed.
- **Through the router, the only model that did real work was Antigravity (`agy`).** Its last run
  went wrong: it deleted your files and built only part of what you asked (section 3).
- **Codex never produced anything for you.** You have no subscription for it. Its "connected"
  result in my report came from my own test (section 5).
- **OpenCode, Claude Code and Freebuff never produced anything for you either.**
- **The token numbers can't be trusted.** One figure was recorded twice, and the numbers were not
  measured by THE-VEL (section 4).
- **Right now the free models have stopped answering in your session.** The last four minutes of
  your session (21:22–21:25 today) were all errors: OpenRouter's free daily limit, Groq's size
  limit, and a bare `ERROR (invalid_request)`.
- **My mistake:** I reported "working" and "connected" based on small test prompts I ran in
  temporary folders. They don't show that THE-VEL works for you. Two of those tests are the only
  two router sessions that ever finished cleanly, and both were mine.

---

## 2. Your sessions, request by request

Your real work was in one session, "hi (fork)", in `C:\Users\sb791\THE-VEL Projects`. The other 11
sessions are a few direct-model tries plus my two test runs.

### Before the router (you picked a model yourself)

| When (IST) | You asked | What happened |
|---|---|---|
| 11-01 23:52 | "hi" (4 times) | **Failed every time.** First: Groq's `whisper-large-v3-turbo` was offered as a chat model ("does not support chat completions"). Second: OpenRouter's "free-models-per-day" limit. Third: Groq `orpheus-arabic-saudi` "requires terms acceptance". Fourth: the daily limit again |
| 11-01 23:55 | "groq" | The model asked what you meant |
| 11-01 23:56 | Java hello world | **Worked**: Groq `gpt-oss-120b` wrote it (`HelloWorld.class` was there later) |
| 11-02 00:02 | Use Playwright MCP to type into THE-VEL's chat | **Failed**: 14 of 16 Playwright tool calls failed. THE-VEL's tool schema didn't match the Playwright server ("target: missing required property"), and the code runner rejected every snippet |
| 11-02 19:28 | Small e-commerce website | **Failed**: `TypeError: terminated (network)` |
| 11-02 19:33 | Add-two-numbers in Java, Python, C, C++ | **Worked**: a direct model wrote `addition_project/` with 5 files |

So before the router, a direct model (Groq) did create files for you twice.

### Through the Universal Router

| When (IST) | You asked | Model | What happened |
|---|---|---|---|
| 11-05 19:18 | "hi" | not recorded | Answered with a greeting |
| 11-05 20:21, 20:23 | "hi" | — | **Failed**: "This model is currently experiencing high demand" (overloaded), twice |
| 11-05 23:00 | "hi" | Old role router ("plan agreed by other models, best of 1") | Answered with a greeting |
| 11-05 23:10 | "hi" | Crouton Alpha (OpenRouter free; it named itself) | Answered with a greeting |
| 11-06 00:59 | "hi" | not recorded | It read your folder and greeted you |
| 11-06 01:00 | Interactive calculator web app | not recorded (the router stored only "router/auto") | **Partly done, then failed.** It wrote `index.html`. A **Reviewer refused the CSS file with "no reason given"** (the old role system), then it wrote it another way. After 20 minutes: `fetch failed (network)`. There was no final answer and no check that the app worked |
| 11-06 22:10 | "which model is now using" | — | It said "I am Gemini 3.6 Flash". No model by that name exists here (agy lists `gemini-3.8-flash-*`). THE-VEL itself never showed you the real model |
| 11-06 22:12 | Delete everything and create an animated phone website | agy (Gemini Flash) | **Refused by the Reviewer, no reason given**, even though you then wrote "continue, I give full permissions". It started writing a page; no result was recorded |
| 11-07 13:51 | Full Amazon/Flipkart-style e-commerce site, frontend + backend; delete everything first | **agy · Claude Sonnet 4.6** (whole task, with its own tools) | **Failed, with damage. See section 3** |
| 11-07 21:22 | The same e-commerce request | — | **Failed**: `ERROR (invalid_request)` with no detail |
| 11-07 21:23 | "hi" | — | **Failed**: `ERROR (invalid_request)` |
| 11-07 21:23–21:25 | The same request, then "hi" (several times) | — | **Failed**: OpenRouter "free-models-per-day" limit, twice; Groq "Request too large… Limit 8000, Requested 9234" tokens per minute; the daily limit again |

Of the router's requests, **none was completed and checked.** The only one that changed files was the
agy run on 11-07, and it did the wrong thing.

---

## 3. The worst failure: your files deleted, a partial project, and a false message

On 11-07 at 13:51 you asked for a full e-commerce site and asked to delete the old files first.

- The router sent the **whole task** to `agy` with Claude Sonnet 4.6, running with its **own** tools
  in your folder.
- `agy` **deleted all your earlier work**: `addition_project/`, `calculator_app/`, the phone website
  and `HelloWorld.class`.
- Between 13:54 and 13:56 it wrote **5 backend files only**:
  - `shopkart/backend/.env`
  - `package.json`
  - `server.js`
  - `models/db.js`
  - `middleware/auth.js`
- There is no frontend and no product pages, and nothing was installed or run. Then it stopped.
- **THE-VEL then told you: "this model can't use tools, so nothing on your computer changed".**
  **That was false.** Your files had been deleted and new ones created. THE-VEL added that note
  because it didn't know the agent had acted by itself.

Today's change ("let capable CLIs act") makes this kind of risk **bigger**, not smaller. Changes
made by a CLI's own tools skip THE-VEL's checkpoints, so THE-VEL can't undo them.

---

## 4. Token usage: what the numbers really are

THE-VEL's records for your router use (`router/auto`):

| When (IST) | Input tokens | Output tokens |
|---|---|---|
| 11-05 23:01 | 8,779 | 88 |
| 11-06 00:59 | 23,922 | 826 |
| 11-06 01:02 | 31,808 | 2,428 |
| 11-06 01:36 | 92,852 | 11,017 |
| 11-06 22:11 | 24,877 | 97 |
| 11-06 22:13 | 74,915 | 781 |
| 11-06 22:17 | **388,037** | **19,972** |
| 11-06 22:21 | **388,037** | **19,972** |

Why you can't trust these:

1. **The same number appears twice** (388,037 / 19,972, four minutes apart). One run was counted
   twice, so the router total of ~1.03 million input tokens is too high by at least 388,037.
2. **THE-VEL didn't measure them.** For CLI agents it copies whatever the agent prints about
   itself (`agy`'s JSON report, Codex's "tokens used" line). THE-VEL never checks them.
3. **A "hi" shows thousands of tokens**, because `agy` adds its own hidden agent prompt of about
   25,000 tokens to every call. Those are real for `agy`'s account, but they aren't your
   conversation.
4. **The model is not recorded**: every row says `router/auto`, so you can't see which model
   used the tokens.
5. **The token figures in my earlier reports** (e.g. "about 70,100 through agy") were also copied
   from the agents' own printouts in my tests, not counted by THE-VEL.

Other token rows look strange too:
- **2,679,683 input tokens** for OpenRouter `nemotron-3.5-super-vl:free` in one session. That's very
  high for a free chat. It probably comes from the tool and skill definitions THE-VEL sends on every
  step plus repeated attempts.
- **0 / 0 tokens** recorded for an Anthropic session, so that row has no usage at all.

---

## 5. Each tool and model provider: what really happened for you

| Tool / provider | In your own use | In my test scripts only | Why |
|---|---|---|---|
| **Antigravity CLI (`agy`)** | **The only one that did work through the router**: greetings, the calculator (partly), the phone page (started), the e-commerce run that deleted your files | Answered test prompts in 57–200 s | Its sign-in gives Gemini Flash, Claude Sonnet/Opus and GPT-OSS. It is slow (about 1–3 min per step) and heavy (about 25k hidden tokens per call) |
| **Codex CLI** | **Never** | Two test prompts answered, and the finder marked it "connected" | **You have no Codex subscription.** Its own settings (`~/.codex/config.toml`: `model = "openrouter/free"`, `model_provider = "openrouter"`) send it to OpenRouter's free model. So it uses the same OpenRouter free daily allowance that is now used up. Calling it "connected" was misleading |
| **OpenCode** | **Never** | Some test prompts answered (14 s–4 min); 3 free models gave no answer in 7 min | Free models congested; your 15 MCP servers made it slow until switched off for THE-VEL's runs |
| **Claude Code** | **Never** | Every test: "Not logged in" | Not signed in; its settings name a model it rejects |
| **Freebuff** | **Never** | Never | No one-shot mode. Piping a prompt failed, its SDK needs a paid key, and screen automation is not allowed. THE-VEL is set up as an MCP server for it, but Freebuff has never used it |
| **OpenRouter (direct)** | One greeting from Crouton Alpha; then **"free-models-per-day" limit** many times | Two test files written (add.js, greet.py) | Free accounts get a small number of free requests per day ("add 10 credits to unlock 1000"). **My tests and THE-VEL's automatic checks used some of your daily allowance** |
| **Groq** | Java hello world and addition project **worked** (before the router); later **"Request too large: limit 8000, requested 9234"**; one model needs terms accepted; a speech model was listed as a chat model | — | Groq's free tier allows 8,000 tokens per minute, and THE-VEL's system prompt and history alone go over that |
| **Gemini API** | "You exceeded your current quota" | — | Free quota used up |
| **Ollama / llama.cpp** | Never | `PORT_UNREACHABLE` / `ECONNREFUSED` | Installed but not running |

---

## 6. Harness bugs you ran into

1. **The Reviewer refused your actions with "no reason given"**: the CSS file, then `rm -rf`
   even after you gave full permissions. This was the old role system, and it has since been deleted.
2. **A false "nothing changed" message** after a CLI changed files itself (section 3).
3. **Errors with no reason**: `Provider stream error: ERROR (invalid_request)` tells you nothing.
4. **The real model isn't shown.** Router sessions record only `router/auto`, and you had to ask the
   model which model it was, which gave a wrong answer.
5. **Context compaction runs on tiny chats and nests itself**: "[Context compaction summary…]"
   messages appear after a few "hi"s, and later ones contain the earlier ones inside them.
6. **The Playwright MCP didn't work**: 14 of 16 calls failed because THE-VEL's tool input didn't match
   what the Playwright server expects, and the code runner took no snippet.
7. **Tools offered in the wrong mode**: `ExitPlanMode` in Build mode; an `AskUser` call with no options.
8. **Unusable models shown as chat models**: a speech-to-text model (Whisper), and a Groq model
   that needs terms accepted first.
9. **Long silences, then a network error**: the calculator run went 20 minutes before
   `fetch failed`, with no answer.
10. **Daily limits not handled**: when OpenRouter's daily free limit is hit, the request still
    goes there and fails, instead of THE-VEL saying "free allowance used up until tomorrow".

---

## 7. What I tried, and what it really proved

Each item below shows what I built or tried, followed by what it proved for **you**.

| # | Attempt | Result in my tests | Proven for you? |
|---|---|---|---|
| 1 | Scan of every AI app (registry, Start Menu, folders, PATH, npm) | Found 17 apps, including Freebuff and both Antigravity apps | Yes: the scan sees your apps |
| 2 | Role router (planner / executor / reviewer, Best-of-N, Debate…) | Ran | **No.** It caused the "Refused by the Reviewer" blocks. Deleted |
| 3 | Whole-task CLI router (the CLI does everything with its own tools) | 3–5 test prompts answered (agy, Codex, OpenCode) | **No.** The one big real task deleted your files and stopped half done |
| 4 | Fairness, time limits, a lean OpenCode setup, startup preparation | Faster in tests (OpenCode 63 s → 3 s to start) | **No**: you never got an OpenCode answer |
| 5 | Model pool: list each CLI's models, test one per group, save it | Saved states and token figures | **No**: the token figures are the agents' own claims (section 4) |
| 6 | Freebuff: one-shot, ACP, piping, SDK, MCP worker | Only the MCP bridge passed, in a test | **No**: Freebuff never did anything |
| 7 | "THE-VEL is the head": models only reply, THE-VEL runs every tool | add.js and greet.py written in my temp folders by OpenRouter Crouton Alpha | **No**: never tried by you in the app. Today the free limits stop it anyway |
| 8 | THE-VEL connects each CLI by itself from its `--help` | agy, Codex, OpenCode marked "connected" | **No**: "connected" means one small test passed. Codex has no subscription behind it |
| 9 | Full system prompt and a per-prompt task section for every model | Tests pass; one test run followed it | **No**: not tried by you |
| 10 | Automated tests (263 server, 272 harness) | All pass | **No**: they use stand-in models, not real ones, so passing them doesn't show it works for you |

---

## 8. Struggles and limits that are real and won't go away by coding

1. **Free models have small daily limits.** OpenRouter's free tier, Groq's 8,000 tokens per minute and
   Gemini's free quota ran out during normal use. THE-VEL's own large prompt (tools, skills,
   AGENTS.md) uses them up faster.
2. **CLI agents are slow and heavy when used as models.** About 1–3 minutes and about 25k hidden
   tokens per step for `agy`. A task with 10 steps can take 10–30 minutes.
3. **CLI agents depend on your own sign-ins and subscriptions.**
   - Codex: no subscription; it is routed to OpenRouter free.
   - Claude Code: not signed in.
   - Freebuff: interactive only.
   - agy: works, through your Antigravity sign-in.
4. **A CLI acting with its own tools can't be undone by THE-VEL**, and THE-VEL can't reliably tell
   what it changed.
5. **Windows limits** the prompt passed on a command line to about 28,000 characters, so CLI models
   see a shortened history.
6. **GUI-only apps** (Antigravity IDE, Claude Desktop, ChatGPT Desktop, Freebuff desktop…) can't be
   connected without screen automation, which the project rules forbid.

---

## 9. Mistakes in how I worked

1. **I called things "working" from small test prompts in temporary folders**, not from your real
   use of the app.
2. **I misunderstood the core idea three times**: roles, then the CLI doing the whole task, then
   wiring each CLI by hand. Each needed a rebuild.
3. **My tests and THE-VEL's automatic checks used up some of your free daily allowance**
   (OpenRouter), which your own requests then hit.
4. **I reported token figures as facts** when they were the agents' own unchecked claims.
5. **I said Codex was "connected"** without saying that it runs on OpenRouter's free model and that
   you have no Codex subscription.
6. **I didn't look at your own sessions until now.** They showed the deleted files, the false
   "nothing changed" message and the repeated limit errors much earlier than my tests did.

---

## 10. Where things stand now

- **Working, and checked on your machine**:
  - the app starts;
  - the scan finds your AI apps;
  - THE-VEL's own tools work (Read, Write, Glob, Bash);
  - `agy` answers when called.
- **Not working for you**:
  - completing a real request through the Universal Router;
  - any model other than `agy` doing your work;
  - trustworthy token figures;
  - Codex, OpenCode, Claude Code and Freebuff doing your work;
  - free direct models today (daily limits hit).
- **Your folder**: holds only the 5 partial `shopkart/backend` files. Your earlier work was deleted
  by the agy run on 11-07 and isn't in THE-VEL's checkpoints, because agy deleted it with its own
  tools.
- **Nothing is committed.**

### Must be fixed before anything else is claimed

1. Never let a CLI act with its own tools in your folder unless THE-VEL has snapshotted it first,
   and never show "nothing changed" without checking the folder.
2. Record and show the real model and the real token count for every reply, once per reply.
3. Detect daily-limit errors, mark that provider "used up until reset", and say so plainly instead
   of retrying it.
4. Make THE-VEL's prompt small enough for free tiers (Groq's 8,000-token limit).
5. Test each change by using the app the way you do, in your folder, and report only what that shows.
But i use the same cli but it have of lot of tokens to use but it says limit reached what is happened , totally project is failured


---
---

# Part 2: the entire project, from the start to now

_Appended 2026-11-07. Part 1 above is unchanged._

## 11. What THE-VEL is meant to be

**THE-VEL** is a coding-agent **harness** that runs locally on this computer, the way Claude Code's
harness runs locally while its model runs on a server.

- **The harness is the head.** It owns the agent loop, the tools (read, write, edit, search, run
  commands, browser, MCP…), permissions, checkpoints, sessions, memory, skills, hooks and the system
  prompt.
- **A model is only the brain.** It reads what the harness gives it and replies with text or
  commands. The harness carries those commands out on the device.
- **On top of the harness: the Universal Router.** One harness for every AI coding tool on the
  device. It automatically finds every CLI agent and model, connects to them without the user doing
  anything, and for each prompt picks the best model that is free right now.
  - Free models first. Paid only with a subscription.
  - Freebuff's daily free hours used first while they last.
  - On a limit or failure, the next model carries on with the whole conversation.

## 12. Timeline of the whole project

| Date | Phase | What was done | Outcome |
|---|---|---|---|
| 10-23 | 0 | Audit of the old prototype; repo scaffold (`shared`, `providers`, `harness`, `server`, `web`) | Done |
| 10-25 | 0 | Tooling: ripgrep, ast-grep, Playwright + Chromium, MCP SDK, SQLite, Windows key store; `npm run doctor` 11/11 | Done |
| 10-25 | 1 | Behaviour study and clean-room specs (no copying from `claude.exe`) | Done |
| 10-25 | 2 | `providers`: Anthropic, OpenAI, Gemini, OpenRouter, Z.ai, Ollama and an OpenAI-format adapter for custom gateways | Done; Gemini, OpenRouter and Groq used live |
| 10-26 | 3 | `harness`: the agent loop | Done |
| 10-27 | 4 | Permissions, hooks, sessions, todos, compaction | Done (compaction has a nesting bug, see 6.5) |
| 10-28 | 5 | Subagents, skills, slash commands, MCP client, plan mode | Done (Playwright MCP calls failed for you, see 6.6) |
| 10-29 | 6–8 | Fastify server with REST/SSE API, key vault; React UI; security hardening | Done |
| 10-30 | 9, 12 | One-command launcher, docs; billing-failure messages, model badge | Done |
| 10-31 | 13 | Parity close-out: hooks, plugin eval, LSP. First 5 git commits | Done; the last commit is from 10-31 |
| 11-01 → 11-02 | (your use) | You used THE-VEL with direct models (Groq, OpenRouter, Gemini) | **The harness worked**: Java hello world and the add-two-numbers project were written. Free-tier limits and odd models caused errors |
| 11-03 → 11-05 | Router v1 | Universal Router with **roles** (Brain, Executor, Reviewer…), Best-of-N, Debate, Cascade, Fan-Out | **Failed**: the Reviewer blocked your writes with "no reason given"; slow; you rejected roles |
| 11-05 → 11-06 | Scan | System scan rebuilt: registry, Start Menu, folders, PATH, npm; Freebuff and both Antigravity apps found | **Worked** |
| 11-06 | Pool | Model pool: list each CLI's models, test one per group, save, watch every 15 min; Freebuff daily window | Built; the test figures were the agents' own claims |
| 11-06 | Router v2 | No roles: rate prompt easy/medium/hard and hand the **whole task** to a CLI agent | **Failed for you**: only agy answered; very slow; false "drained" |
| 11-06 | Freebuff | Tried one-shot, ACP, piping, SDK; set up as an MCP worker | **Failed**: Freebuff never took a task |
| 11-06 → 11-07 | Router v3 | Fairness, time limits, lean OpenCode, startup preparation, unknown CLIs from `--help` | Faster in tests; **you never got output from anything but agy** |
| 11-07 13:51 | (your use) | E-commerce request through router v3 | **Failed with damage**: agy deleted your files, wrote 5 backend files, false "nothing changed" |
| 11-07 | Router v4 | "THE-VEL is the head": the router picks a model; THE-VEL runs every tool; CLI models as brains in text-command mode | Worked in my temp-folder tests only |
| 11-07 | Router v5 | THE-VEL connects each CLI by itself from its `--help`; full system prompt and a per-prompt task section to every model | agy, Codex, OpenCode "connected" in tests; **not proven for you** |
| 11-07 21:22 | (your use) | E-commerce request again | **Failed**: `invalid_request`, OpenRouter daily limit, Groq size limit |

## 13. How the project is built

| Package | What it holds |
|---|---|
| `packages/harness` | The agent loop, all tools, permissions and modes, hooks, sessions, checkpoints, compaction, skills, subagents, plugins, MCP client, LSP, the system prompt, the `thevel` CLI |
| `packages/providers` | Adapters for each model API, and the model catalogue |
| `packages/server` | HTTP/SSE server, session manager, key vault, system scan (`desktop-scan.ts`, `app-registry.json`), CLI agents (`agents.ts`, `acp.ts`), model pool (`model-pool.ts`), **the router** (`router/`: `rate.ts`, `router.ts`, `models.ts`, `cli-text.ts`, `connect.ts`, `brief.ts`, `transports.ts`), MCP bridge for workers (`mcp-bridge.ts`) |
| `packages/web` | The React app: chat, Router panel, settings, browser and terminal panels |
| `packages/shared` | Data shapes shared by server and app |

Data on this machine:
- `~/.harness/data/harness.db`: sessions, messages, tool calls, tokens.
- `~/.harness/model-pool.json`, `~/.harness/cli-connections.json`, `~/.harness/settings.json`.
- API keys in the Windows key store (never in files).

## 14. The harness: working well

You said the harness itself works well, and your sessions agree. When a model with tool support
got your request directly, THE-VEL's loop, tools and checkpoints did the job.

Working, with evidence from your use or live checks:
- **Agent loop and tools**: Read, Write, Edit, Glob, Grep, Bash (Git Bash on Windows, background
  shells), WebFetch, WebSearch, TodoWrite, Skill, Task (subagents), AskUser, Browser, Lsp.
- **Sessions**: resume, fork, checkpoints and revert, memory files (`AGENTS.md`), auto-memory.
- **Permission modes**: Auto, Manual, Accept edits, Plan, Bypass; workspace trust.
- **Plan / Build**, slash commands (/help, /clear, /compact, /model, /memory, /todos, /cost,
  /resume, /init, /doctor, /revert…), `!` shell mode, messages typed during a run.
- **Skills** (~560 in packs), **plugins**, **marketplaces**, **hooks** (23 events), **MCP**
  (stdio, HTTP, SSE, WebSocket, OAuth), **LSP**.
- **App panels**: terminal (real shells), shared browser with drawing tools, scheduled tasks,
  background tasks, worktrees, output styles, status line.
- **Providers**: Gemini (live: full project build), OpenRouter (live, until its free daily limit),
  Groq (live: your Java and addition projects).

Harness problems that are still real (from Part 1):
- context compaction runs too early and nests its summaries;
- the Playwright MCP calls failed;
- tools offered in the wrong mode (ExitPlanMode, AskUser without options);
- non-chat models offered as chat models;
- errors that say only `ERROR (invalid_request)`.

## 15. The router: not working well

| Version | Idea | What really happened |
|---|---|---|
| v1: roles | Different models as Brain, Executor, Reviewer; voting modes | Reviewer blocked your writes with no reason; slow; removed |
| v2: whole task to a CLI | Rate the prompt; the chosen CLI does everything with its own tools | Almost everything went to agy; others failed or were too slow; false "drained" |
| v3: faster, fairer | Time limits, startup preparation, lean OpenCode, any CLI | Faster in tests, but in your app only agy answered. Its big run deleted your files |
| v4: harness is the head | Router picks a model; THE-VEL runs every tool | Correct design; worked in my tests; blocked for you today by free-tier limits |
| v5: connects CLIs by itself | THE-VEL learns how to drive each CLI from its `--help` | "Connected" agy, Codex, OpenCode in one probe each; not proven on your real work |

Why the router failed overall:
1. **It was built and checked in my test folders**, not on your real use.
2. **The free direct models it relies on have small daily limits.** Those were used up, partly by my
   own tests.
3. **The CLIs other than agy aren't really usable for you.**
   - Codex: no subscription; it goes to OpenRouter free.
   - Claude Code: not signed in.
   - OpenCode: its free models are congested.
   - Freebuff: interactive only.
4. **When a CLI did the whole task with its own tools, THE-VEL lost control**: deleted files, a
   false message, no undo.
5. **Too many rewrites** (five router versions in three days) because I misread the core idea.

## 16. Why only Antigravity works: it isn't an API key

You thought agy works because of an API key. It doesn't use one. Its own log says it signs in with
**your Google account through OAuth** ("OAuth: authenticated successful"). With that sign-in,
Antigravity gives your account its own allowance of models: Gemini 3.8 Flash (high, medium, low),
Claude Sonnet 4.6, Claude Opus 4.6 and GPT-OSS 120B. That allowance is separate from, and much
bigger than, the free API tiers.

- **agy**: Google account sign-in → large allowance → **works**.
- **Gemini API key** (in THE-VEL's providers): the free API quota → "You exceeded your current quota".
- **OpenRouter key**: free models allow only a small number of requests per day → "free-models-per-day".
- **Groq key**: free tier allows 8,000 tokens per minute → "Request too large".
- **Codex**: no subscription; set to OpenRouter free → the same OpenRouter daily limit.
- **Claude Code**: not signed in → nothing.

A `GOOGLE_API_KEY` variable is also set on this computer, but agy's log shows it signed in with
OAuth, not with that key.

## 17. Your question: "the CLI has plenty of tokens, but THE-VEL says limit reached"

The "limit reached" messages you saw were mostly **not** about agy's allowance:

1. **They came from other providers**, not from the CLI you use. In your session the limit errors were:
   - OpenRouter's **free-models-per-day** (11-01, and four times on 11-07 21:23–21:25);
   - Groq's **8,000 tokens per minute** (THE-VEL sent 9,234);
   - the **Gemini API** quota.
   Your agy sign-in still had plenty left. The router simply wasn't using it at those moments,
   because it put the free API models first.
2. **A bug in the old router (fixed on 11-06) marked models "drained" by mistake.** It searched the
   agent's whole output for words like "limit" or "429". That output included your own task text
   echoed back, so a normal reply could be read as a limit. A model marked that way was then rested
   and skipped, even though its account was fine.
3. **"Busy" was counted as "limit".** A temporary `503 No capacity` (agy's GPT-OSS model, once)
   or "high demand" was treated like a used-up allowance, and the model was set aside.
4. **The model's name wasn't shown.** Every reply was recorded as `router/auto`, so you couldn't see
   that the limit came from OpenRouter or Groq rather than from agy.

So using the same CLI yourself works, because it uses your sign-in directly. THE-VEL's router tried
other providers first, hit their limits, and said "limit reached" without saying whose limit it was.

## 18. Scorecard

| Part | State |
|---|---|
| Harness (loop, tools, permissions, sessions, skills, MCP, UI) | **Working** (with the bugs in section 14) |
| System scan of AI apps | **Working** |
| Direct models through the harness | **Worked**, until free-tier limits |
| Universal Router: picking a model per prompt | **Built, not working for you** |
| Router: falling back to the next model | **Works in tests**; in your use, every fallback hit another limit |
| agy through the router | **Answered**; its one big task did damage |
| Codex, OpenCode, Claude Code, Freebuff through the router | **Never produced output for you** |
| Token figures | **Not trustworthy** (copied from the agents, one counted twice, model not recorded) |
| Automated tests (263 + 272) | Pass, but use stand-in models, so they don't prove real use |
| Committed to git | Nothing since 10-31; about 148 changed files are uncommitted |
