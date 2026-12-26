# THE-VEL engineering report — Part 2: the Universal Router

The Universal Router is how THE-VEL uses **every model on the device** as its brain:
- the API-key providers;
- local models;
- every installed **CLI coding agent** (Codex, Copilot, agy, Claude Code, Gemini, OpenCode, Qwen,
  Goose, Aider, and any other agent it finds).

THE-VEL finds and connects those agents by itself and routes each prompt to the best one available.
THE-VEL stays the head throughout: it runs the tools, with its own permissions and checkpoints. A
connected agent only *thinks* and replies with commands.

All code is in `packages/server/src/router/`, plus `agents.ts`, `acp.ts`, `model-pool.ts`,
`desktop-scan.ts`, `bridge.ts`, `routes/router.ts` and `routes/providers.ts`. Read
[Part 1](PART1_HARNESS.md) first: the router is just a `ProviderAdapter` inside the harness loop.

Line numbers were taken on 2026-11-09 (commit `9f6f754`).

---

## 1. The one idea that makes it fit: the router is a model

`router/index.ts` defines `RouterAdapter implements ProviderAdapter`:

```ts
id = "router"; displayName = "Universal Router"
static model() → { provider: "router", id: "auto", contextWindow: 128_000, supportsTools: true, supportsThinking: true }
stream(req, ctx, signal) → this.router.stream(this.state, req, this.cwd, signal)   // ModelRouter
```

`SessionRuntime.resolveProvider` (`session/manager.ts:1108`) returns a `RouterAdapter` when the
session's provider is `"router"`. From then on, the harness `AgentLoop` (Part 1 §5) runs unchanged:

- it builds the request: system prompt, history and tool schemas;
- it calls `stream()`;
- it receives `text-delta`, `thinking-delta` and `tool-call` events, plus `answered-by` and `usage`;
- it executes the tool calls itself, through the permission pipeline;
- it calls `stream()` again with the results.

**So no CLI agent ever runs a tool for THE-VEL.** An agent's output is parsed into ordinary
`tool-call` events, and THE-VEL runs those events. The agent is only allowed to act itself in one
case, covered in §8.

Each adapter keeps `RouteState` (`models.ts:76`) for its session:

```ts
{ key: uuid,                 // this chat's identity: one live ACP session per chat+agent
  current: ModelCandidate|null,  // the model doing the prompt in progress (kept across its steps)
  queue: ModelCandidate[],   // ranked fallbacks for this prompt
  rating: Rating|null, brief?: string, resolve: Resolve }
```

## 2. Big picture

```
 user prompt
     │
     ▼
 AgentLoop (harness) ──stream()──► RouterAdapter ──► ModelRouter.run()        (models.ts)
     ▲                                                   │
     │ tool-call events                                  ├─ new prompt? ratePrompt → taskBrief → rank()
     │ (THE-VEL runs them:                               │
     │  permissions, checkpoints)                        ├─ candidate = current ?? queue.shift()
     │                                                   │
     └──────────── text / tool-call events ◄─────────────┤   open(candidate):
                                                         │    direct  → provider adapter (API key / local)
                                                         │    cli-text → by the agent's PROVED way:
                                                         │        LOCAL-HTTP  opencode-server.ts
                                                         │        CLI-ACP     acp-brain.ts  (live session)
                                                         │        MCP-SERVER  mcp-agent.ts
                                                         │        CLI-HEADLESS cli-text.ts → transports.runHeadless
                                                         │        PTY         pty-agent.ts
                                                         │    agent (last resort) → Router.route (agent's own tools,
                                                         │                           snapshot + diff)
                                                         │
                                                         └─ failed before output? classify → rest → next candidate
```

The ways to reach each CLI agent are not configured anywhere. **`Connections` (`connect.ts`)
finds and proves them at startup** (§4), and `ModelRouter.rank()` only uses agents with a proved
way.

## 3. Startup sequence (`start.ts:207-239`, `routes/router.ts` `prepareAgents`)

```
app.listen
  └─ prepareAgents(ctx)                              routes/router.ts:59
       1. startScan(ctx)        → desktop-scan + findCliAgents()      (§3.1)
       2. modelPool.refresh()   → list every agent's models          (§6)
          └─ verifyGroups()     → ≤1 real test per quota group per agent version (autoVerify)
     router.setPreparation(ready)   // a prompt that arrives early waits ("Getting the models … ready")
  └─ then: modelPool.watch()        // re-list every 15 min
  └─ connect():                     // every 30 min again
       connections.connectAll(scannedAgents)                          (§4)
       log "THE-VEL: CLI connections: …"
       keepAgentsReady(agents connected over CLI-ACP)                (§5.2)
```

Nothing here needs the user to do anything. The only user actions the router can ever need are
the agents' *own* sign-ins and setups, and THE-VEL never performs those (§10).

### 3.1 Discovery: which CLI agents are on this machine (`agents.ts`)

There are four sources, merged into the `CLI_AGENTS: CliAgentDef[]` table:

1. **Built-in definitions** (`agents.ts:59-215`): claude-code, codex, gemini-cli, qwen-code,
   cursor-agent, copilot-cli, aider, opencode, goose, amp, droid, antigravity-cli, freebuff, crush,
   and the ACP adapters `claude-code-acp` and `codex-acp`.
2. **Unknown agents on PATH** (`discoverUnknownAgents`, `:441`): every `.exe` or `.cmd` on PATH
   whose name matches `AGENT_NAMES` is examined, up to 30. Its own `--help` is read and turned into
   a definition by `defFromHelp` (`:394`), which recognizes:
   - **ACP forms:** `--experimental-acp`, `--acp`, an `acp` subcommand, `--mode acp`,
     `exec --output-format acp-daemon` and `agent stdio`.
   - **One-shot forms:** `--print`, `--prompt`, `exec`, `run`, `--message`, `--execute` and
     `chat --no-interactive`.
   - **Model flags:** `--model` and `-m`.

   The new agent gets the id `auto-<name>`.
3. **The catalog** (`addCatalogAgents`, `router/cli-catalog.ts`, `cli-catalog.json`): 113 agents
   built from 372 GitHub READMEs (the awesome-cli-coding-agents list and Termdex). Each records its
   binary, install command, and documented one-shot, ACP, MCP-server, RPC and server forms. An
   installed catalog agent is added with id `cat-<id>`.
   - `looksLike(agent, help)` guards against name clashes: the program's help must mention the
     agent's name or repo, plus words like prompt, agent or model. Without this, a program such as
     `forge` would be mistaken for an agent.
4. **The official ACP registry** (`addRegistryAgents`, `router/acp-registry.ts`): 45 agents.
   - A snapshot ships in `acp-registry.json`; it is refreshed daily into
     `~/.harness/acp-registry.json`.
   - `localAcpAgents()` uses an entry only if that agent is **already installed**: its binary is on
     PATH, or its npm package is global (found through `npm root -g` and the package's `bin`).
   - `ADAPTER_FOR` maps installed ACP adapters to their agents (`claude-acp → claude-code`, …).
   - **It never downloads anything.**

`findCliAgents()` (`:544`) then checks every definition in parallel:
- **Locate** the program with `which` (a cached PATH index). If it's not on PATH, look in
  `homePaths`.
- **Read its help** with `helpOf` (cached on disk in `~/.harness/agent-help-cache.json`, keyed by
  file, size and mtime).
- **Mark** the agent `ready` if its help contains the required flags, and `acp` if its ACP check
  passes.

Typical time: about 4 s with the cache, about 17 s cold. All of this discovery is skipped under
vitest.

`acpCommand(agentId)` (`:569`) resolves how to start an agent in ACP mode: the agent's own flag,
or an installed adapter's `file`. npm `.cmd` shims are unwrapped (`unwrapShim`) so the real script
runs without a shell where possible.

`agentEnv(agentId, cwd)` (`:578`) is the environment for **every** agent process. It:
- drops `HARNESS_*` and `npm_*`;
- on Windows, drops `TERM`, `COLORTERM` and `TERM_PROGRAM` (Aider refused to run with Git Bash's
  `TERM`);
- sets **`BROWSER` to a no-op command**, so no agent can open the user's browser (Aider opened
  `openrouter.ai/models` from an error link);
- merges `leanConfig` (for example, OpenCode's MCP servers switched off for routed runs).

## 4. Connecting: the connection ladder (`router/connect.ts`)

`Connections` is THE-VEL's own connector. It is persisted at `~/.harness/cli-connections.json`.

> **Doc drift warning.** The header comment of `connect.ts` (lines 1-30) still describes an older
> design: "ACP not used", "proved again on every start", "API-key agents not used". The code
> below is the truth: ACP is the preferred way, proofs are kept for 6 h, and API-key-backed
> agents are used and labelled. Update that comment when you touch the file.

### 4.1 The record

```ts
Connection = {
  agentId, name, agentVersion,
  state: "connected" | "testing" | "quota exhausted" | "rate limited" | "busy" | "not signed in"
       | "uses an API key" | "no way found" | "interactive only",
  transport: "CLI-ACP" | "LOCAL-HTTP" | "MCP-SERVER" | "CLI-HEADLESS" | "PTY" | "MCP-WORKER" | "API-KEY" | "INTERACTIVE-ONLY" | null,
  way: WayOption | null,          // the exact proved way: args, inline/file prompt, structured, transport, file
  handshakeOk: boolean,           // the protocol works (something came back)
  hasUsableQuota: boolean,        // a real model gave a real answer to a real task
  answeredModel, unavailable?: { state, until, reason }, note,
  tried: [{ way, transport, command, ok, ms, error, answeredModel }],   // every attempt, real errors
  at, finder: FINDER_VERSION
}
```

**`handshakeOk` and `hasUsableQuota` are kept apart on purpose.** Codex was once called
"connected" after a handshake, with no subscription behind it. Only both facts together make an
agent `connected`.

### 4.2 Building the ways for one agent (`work()`, `connect.ts:~360-430`)

The ways are tried best first:

| # | Transport | When it is offered | How it is driven |
|---|---|---|---|
| 1 | **LOCAL-HTTP** | OpenCode, when its help shows `serve` | `opencode-server.ts` (§5.1) |
| 2 | **CLI-ACP** | the definition has `acp` | `acp-brain.ts` (§5.2) |
| 3 | **MCP-SERVER** | `def.mcpServer` from the catalog, or `mcp-server` in its top-level help | `mcp-agent.ts` (§5.3) |
| 4 | **CLI-HEADLESS** | `waysFromHelp(def, help, shell)`, unless the agent is interactive-only | `cli-text.ts` with `transports.runHeadless` (§5.4) |
| 5 | **PTY** | always, as the last rung (`actsItself: true`) | `pty-agent.ts` (§5.5) |

`waysFromHelp` (`:122`) builds the one-shot variants from the agent's own help:
- **Read-only mode.** The `READ_ONLY` table recognizes `--mode plan`, `--permission-mode plan`,
  `--approval-mode plan`, `--sandbox read-only` and `--agent plan`.
- **Forced reply shape.** If the help offers `--json-schema` or `--output-schema`, the ways using
  it are tried first. The schema is passed as JSON text, or as a file.
- **Prompt delivery.** The prompt goes inline, or in a file. Inline is never used through a `.cmd`
  shell, whose quoting would break it.

**Order.** Ways in which the agent cannot act come first, then ways in which it can
(`wayMayAct`). A way that worked last time goes first again, unless it is one that can act.

**Skip rules** (avoid spending the user's allowance):
- **Proved recently.** A connection proved within `KEEP_PROVED_MS` (6 h), with the same agent
  version and the same `FINDER_VERSION` (now 9), is kept on restart with no new prompt (in the
  constructor).
- **Known to be out.** An agent whose `unavailable` (quota or sign-in) hasn't reset yet is not
  tried.
- **Nothing new to try.** If an agent has `no way found` with the same version and finder, and
  every way was already tried, it is kept as it is.
- **Changed tries.** Raising `FINDER_VERSION` throws out saved results when the set of ways
  changes. `connectAll` removes saved agents that are no longer installed.

### 4.3 Proving one way: `tryWay()` (`connect.ts:188`)

1. Make a temporary folder (`thevel-connect-*`) and send the **probe task** (`PROBE`, `:163`):
   one tool, `Write`, and the message "Create the file probe.txt containing the word ok".
2. Stream the reply through the transport for that way, with a timeout of 5 min (`TRY_MS`; agy
   took 70–200 s per step).
3. Judge the result:
   - **ok:** a `tool-call` named `Write` whose arguments mention `probe.txt` (the agent replied
     with a command for THE-VEL), **or** `probe.txt` exists on disk (the agent did it itself, so
     `actsItself: true`).
   - **unavailable:** `classifyUnavailable(error)` (§7) gives QUOTA, RATE, BUSY or AUTH.
   - **failed:** anything else, with a real reason, for example "Answered without a command: …".
4. Close any ACP or MCP session the probe opened, and delete the folder.

If the probe model is refused, the agent's **default model** gets one more try. On LOCAL-HTTP, up
to 3 other free models are tried when one model's quota is used up (OpenCode Zen limits each free
model separately).

`commandOf()` records the real command line, with the prompt left out, so the UI shows what was
actually run.

`apiKeyBacking("codex")` reads `~/.codex/config.toml`. If Codex's `model_provider` isn't OpenAI's
own sign-in, the connection is labelled with the API-key provider that really answers.

## 5. The five transports, in code

Every transport is an async generator yielding the same `ProviderEvent`s. The router and the
harness loop can't tell them apart.

### 5.1 LOCAL-HTTP: OpenCode's own server (`router/opencode-server.ts`)

- THE-VEL starts one `opencode serve --port 0 --hostname 127.0.0.1` and reuses it.
  `openCodeHandshake()` checks `GET /global/health`.
- Each step makes a session, then `POST /session/:id/prompt_async` with **every OpenCode tool
  switched off**, THE-VEL's system prompt and the chosen model, then polls the session.
- **Why `prompt_async` and polling:** when OpenCode's free quota is out, the synchronous call stays
  open for minutes while OpenCode retries. Polling reads the structured `info.error` as soon as
  OpenCode records it.
- The server returns the facts THE-VEL needs: the model that really answered (`info.modelID`),
  token counts (`info.tokens`, sent as a `usage` event) and structured errors.
- `providerAndModel("google/gemma…")` splits the provider prefix; a bare id is OpenCode's own Zen
  model.

### 5.2 CLI-ACP: one live session per chat (`acp.ts` + `router/acp-brain.ts`)

**`AcpClient` (`acp.ts`)** speaks Agent Client Protocol as newline-delimited JSON-RPC 2.0 over the
agent's stdio:

- **THE-VEL → agent:** `initialize` (declaring `fs.readTextFile` and `fs.writeTextFile` only when
  access isn't "read"), `session/new` (3 min timeout; models come from the `models` field or a
  `model` config option), `session/prompt`, `session/set_model`, `session/set_mode`,
  `session/cancel`.
- **agent → THE-VEL:** `session/update` notifications (message chunks, thoughts, tool calls),
  `session/request_permission`, `fs/read_text_file` and `fs/write_text_file` (inside the
  workspace only).
- Process handling: `spawn` with `windowsHide`. `.cmd` agents run through `ComSpec`.
  `close()` kills the whole process tree (`killTree`).
- Helpers: `takeOutput()` returns and clears the collected answer; `alive` reports whether the
  process is running.

**`acp-brain.ts`** uses the agent as a brain:

- **Opening** (`openBrain`): a new `AcpClient` with access `"read"`, whose permission callback
  allows only `read`, `search`, `think` and `fetch`. Requests to edit, delete or run anything are
  **refused**, and each refusal is shown as a thinking note. The client then calls
  `setMode("plan")` wherever the agent offers it.
- **One session per `RouteState.key + agentId`** (`brains` map). The session is kept 3 h idle,
  with at most 8 live sessions (`MAX_LIVE`; the oldest is closed).
- **Ready spares:** `keepAgentsReady(agentIds)` (called from `start.ts` for agents connected over
  CLI-ACP) keeps one started session per agent ready (`spares`). A 60 s health check replaces dead
  ones. The first prompt therefore doesn't pay the start-up cost (agy: 10.6 s).
- **Each step** (`acpBrainStream`):
  - **First step,** or after the history shrank (compaction or `/clear`): it sends the whole
    `textModePrompt(req)`.
  - **Later steps** send only `newPart(messages, brain.sent)`: THE-VEL's new tool results (4 k
    characters each) and any new user text. This is the main speed win. Measured: step 1 took
    83.6 s and step 2 took 33.5 s in the same session.
  - It calls `setModel()` when the chosen model changes and yields `answered-by` with the model the
    agent reports.
  - It streams thoughts and refusal notes as `thinking-delta`.
  - At the end, `parseStructured(reply) ?? parseReply(reply)` turns the reply into text and
    `tool-call` events.
  - `⚠ API error` retry lines are moved to thinking.
  - An empty answer is an `error`, so the router moves to the next model.

### 5.3 MCP-SERVER: the agent as an MCP tool (`router/mcp-agent.ts`)

Some agents can run as an MCP server (`codex mcp-server`, `claude mcp serve`). THE-VEL starts that
server with the harness's own `McpManager` (stdio, 120 s connect) and lists its tools.
`pickPromptTool(tools)` then chooses what to call **from the schemas alone, with no per-agent
code**:

- the prompt field is the first string property named like
  prompt/message/task/query/input/instruction, else the first required string;
- read-only is requested wherever the schema allows it: an enum containing `"read-only"`
  (sandbox), `"plan"` (mode), and an approval enum value `"never"` only together with read-only;
- if another required field can't be filled, that tool is not used.

The tool's text result is parsed like any other reply.

### 5.4 CLI-HEADLESS: one prompt in, the answer out (`router/cli-text.ts`, `router/transports.ts`)

- **The prompt.** `textModePrompt(req, structured, mayAct)` (`cli-text.ts:67`) builds one text
  prompt containing:
  - the role: "You are the brain inside THE-VEL… Do NOT use any tool of your own";
  - the command format;
  - THE-VEL's tool list;
  - THE-VEL's system prompt (`systemPart`, which cuts the middle when it is too long);
  - the whole conversation as a transcript, ending "Your reply (commands, or the final answer):".
- **The command format the agent must answer with:**
  ```
  <tool_call>{"name": "Write", "arguments": {"file_path": "a.js", "content": "..."}}</tool_call>
  ```
  When the agent supports a forced shape (`--json-schema`), the reply schema `REPLY_SCHEMA`
  (`{ text, tool_calls[] }`) is used instead.
- **Parsing** (`parseReply`, `:103`) extracts every `<tool_call>` block. It also accepts the
  `Name<param_key>…</param_key><param_value>…</param_value>` form some models use.
- **Running.** `runHeadless` (`transports.ts:102`) runs the agent with the way's args, replacing
  `{prompt}`, `{schema}` and `{schemaJson}`, with `access: "read"`, `agentEnv` and `windowsHide`.
  It yields `text` and `exit` chunks.
- **Turning the run into events** (`cliTextStream`, `:253`):
  - `answered-by` is marked `modelSource: "requested"`, because headless agents don't report the
    model.
  - Usage is taken **only from a structured field** of the agent's JSON (`structuredUsage`), marked
    `includesAgentOverhead`.
  - An empty reply, a JSON result marked as an error (`is_error`, a non-SUCCESS `status`) or a
    non-zero exit becomes an `error`.
  - Otherwise the reply becomes text and `tool-call` events.

This way is the slowest. Every step starts the agent fresh and re-sends the whole conversation
plus the agent's own hidden prompt.

### 5.5 PTY: a hidden terminal, the last rung (`router/pty-agent.ts`)

This is for agents with no one-shot, ACP, server or MCP mode.

1. Start the agent in a node-pty ConPTY (220×60, `TERM=xterm-256color`).
2. Wait until the screen is quiet (`readyQuietMs` 4 s, at most 60 s).
3. **Setup-screen guard:** if the screen matches `SETUP_SCREEN` (sign in, log in, API key, choose
   or select a provider, get started, set up, trust this folder…), **stop** with an auth error.
   THE-VEL never answers an agent's setup screen; pressing Enter there once made cline open a web
   page.
4. Paste the prompt in bracketed-paste mode (`ESC[200~…ESC[201~`), then press Enter. If the screen
   doesn't start working, press Enter once more, then type the prompt as one line.
5. Read until quiet (`answerQuietMs` 10 s, at most 15 min). `stripTerminal` removes colour,
   cursor and title codes and box-drawing characters.
6. Parse the commands. Only the commands are trusted from a screen; the rest is shown as the
   agent's words.

The agent keeps its own tools in a terminal, so this way is `actsItself`. It runs only for agents
the user gave direct access, between a snapshot and a diff (§8).

### 5.6 MCP-WORKER: the reverse bridge (`bridge.ts`, `mcp-bridge.ts`)

Apps that can't be driven at all (desktop apps, Freebuff) can instead run THE-VEL *as their MCP
server* (`node packages/server/dist/mcp-bridge.js --port 4747`). They then pull tasks:
`POST /api/bridge/next`, `/submit`, `/register`, `/message`.

- `MCP_APPS` and `connectMcpApp` (`agents.ts`) add THE-VEL to such an app's MCP settings, keeping a
  backup of the file.
- Connected workers appear in `Router.rank()` as candidates with the `/worker` suffix.

## 6. The model pool: what each agent can run (`model-pool.ts`)

The pool is persisted at `~/.harness/model-pool.json`.

- **Listing** (`refresh`, `:370`) is free, because no model is called. Lists are read at startup and
  every 15 min (`watch`).
  - `LISTERS` hold per-agent list commands: `agy models`, `opencode models --verbose` (with
    prices), and so on.
  - Other agents get one entry, "default (the model its own settings pick)".
  - Each model gets `access` (free, login, paid, unknown), a `tier` (`tierOf` reads the name:
    fast, balanced or strong), a `quotaGroup`, its context window and tools support.
  - Changes are recorded and shown: new models, removed models, agent updates.
- **Testing** (`verifyGroups`, `:510`): **one** real test per quota group, re-done only when the
  agent's version changes. It picks the cheapest model in the group: the fastest tier, then
  "lite/mini/nano" variants. The default budget is `probesPerAgentPerDay: 3` with
  `autoVerify: true`. Paid models are tested only when the user asks (`checkPaid`), because that
  costs money.
- **Usable models** (`usableModels`, `:538`): free and sign-in models first, tested ones first.
  Paid models only after a passed test *and* the user's permission.
- **Daily windows** (`spendFirst`, `minutesLeft`): for apps with a daily time allowance, the
  router uses them first while the window is open and sets them aside once it is used up.

> **Two kinds of real-prompt tests exist.** Pool tests (one per quota group per agent version) and
> connection proofs (§4.3, once per 6 h per agent) both spend real prompts. Merging them, so that a
> connection proof also counts as the pool test, is a sensible next cleanup.

## 7. Failure classification (`router/availability.ts`)

`classifyUnavailable(error)` decides **only** from:
- an HTTP status;
- the error kind an adapter mapped;
- error strings providers document.

**It never reads the model's answer text.** This is a hard rule: once, a user's task text that
mentioned "rate limit", echoed back by an agent, set healthy models aside.

| State | Signals | Retry |
|---|---|---|
| BUSY | 5xx, "high demand", "overloaded", dropped connection, timeout | a couple of minutes |
| RATE_LIMITED | 429, "tokens/requests per minute", "too many requests" | `Retry-After` |
| QUOTA_EXHAUSTED | 402, "free-models-per-day", "exceeded your current quota", "insufficient credits", "add credits to your account", "subscribe to opencode go"… | next reset (daily: next midnight UTC) |
| AUTH | 401/403, "not logged in", "please run /login", "authentication required", "invalid api key", "login to openrouter" | 30 min |

## 8. Routing one prompt (`router/models.ts` `ModelRouter`)

### 8.1 On a new prompt (`run`, `:~175`)

1. `waitUntilReady()`: wait for startup preparation, showing the current step as thinking.
2. `ratePrompt(text)` (`rate.ts`) gives easy, medium or hard **with no model call**. Signals:
   - hard words (architect, refactor, migrate, race condition, security audit…) add 3;
   - medium words (implement, add a feature, write tests, build…) add 1.5;
   - easy words (typo, rename, explain…) subtract 1.5;
   - naming 3 or more files adds 2;
   - a stack trace adds 1;
   - length: over 120 words adds 1.5.
3. `taskBrief(text, rating)` (`brief.ts`) writes a short "# This task" section: its kind, size,
   named files and how to work it. `withTaskBrief` adds it to the **latest user message** inside
   `<harness_reminder>`, not to the system prompt, so prompt caching keeps working.
4. `rank(level)` (`:131`) builds the candidates:
   - **direct:** every connected API-key or local model with tool support. Free and local models
     only, because `allowPaid` is currently hard-wired to `false` in `routes/providers.ts:82`.
     - Score = `FIT[level][tier] + 20`.
     - Minus 25 for models under 7 B parameters (`paramsB`, which reads the name).
     - Minus 4 per recent use of the same provider, which spreads the load.
     - Models that are resting are skipped.
   - **cli-text:** for every pool agent with a **proved way** (`connections.wayFor`) that is
     `ready`:
     - If the proof answered with the agent's default model, there is one candidate
       `<agent>/default`, scored at the balanced tier + 10.
     - Otherwise there is one candidate per usable pool model. Through LOCAL-HTTP, only free
       models.
     - A way that can act is used only if `routerSettings.mayActDirectly(agent)` allows it.
   - All candidates are sorted by score.
   - **agent (last resort):** up to 3 whole-task candidates (score −100), only for agents the user
     gave direct access.
5. A thinking line is shown: "Router: hard (asks for refactor; …). Best: A, B, C".

### 8.2 Each step (`run` loop)

- **Pick.** `current` (the model that already has this prompt) is used, else the next queue entry.
  Resting entries are skipped.
- **Announce.** Yield `answered-by` with `identityOf(c)`: the app, model and transport, recorded
  honestly.
- **Run.** `open(c, withBrief(req))` picks by kind (§2): direct → resolve the provider →
  `adapter.stream`; cli-text → the proved way's transport.
- **Failure before any text or tool call:**
  - **unavailable** (§7): rest that key until the reset. Quota or AUTH on a direct model rests the
    whole provider (`provider/*`). AUTH on a CLI also calls `connections.markUnavailable`.
  - **any other error:** rest the key 10 min (`FAILED_REST_MS`).
  - Show "✗ … Next model takes this step…" and continue with the **same request**, so the next model
    gets the whole conversation, tool calls and results.
- **Success:** `noteAnswer` records it, `current = c` (this model keeps the prompt for its next
  steps), and the step returns.

### 8.3 When an agent may edit files itself (`guarded`, `snapshot.ts`)

By default **"Require harness-owned writes" is on** (`routerSettings.harnessOwnedWrites`), and no
agent may act itself. The user can grant **direct access** per agent (`directAccess`). Then:

1. `takeSnapshot(cwd)` copies the project **outside** the project, to
   `~/.harness/data/snapshots/<folder>/<id>/`. The copy lives outside because an agent that
   deletes "everything in the folder" would also delete a copy kept inside it.
   - It skips `node_modules`, `.git`, `dist` and similar build or cache folders.
   - Limits: 20 k files, 500 MB in all, 50 MB per file.
   - **If the copy fails, the agent is not run.**
2. The agent runs (PTY, a way that can act, or the whole task).
3. `diffSnapshot` and `describeChanges` produce the **real** list of what changed. That list goes
   into the answer, even when the run failed or was stopped (`GuardRef`).

This exists because, on 2026-11-07, an agent deleted project files and the harness reported that
nothing had changed.

## 9. The `Router` class (`router/router.ts`): shared bookkeeping

`Router` holds state that every session shares:

- **Rests:** `rest(key, ms, reason, state)` and `restOf(key)`, which also checks `provider/*`.
  `resting()` lists them for the UI.
- **Spreading:** `recentUse(id)` counts recent picks per agent or provider, so work is spread
  instead of piling on one.
- **Decisions:** `startDecision`, `noteAnswer` and `noteFailure` record the decision log the UI
  shows.
- **Preparation gate:** `setPreparation`, `preparationStep` and `waitUntilReady`.
- **Pool-based ranking:** `rank(level)` scores each usable pool model:
  - `FIT[level][tier]`;
  - benchmark priors from `routerSettings.prior` (the user's `model-benchmarks.json`, with each
    entry's source and date; THE-VEL ships none);
  - +3 if tested;
  - +2 if it supports tools;
  - a recent-use penalty;
  - +4 if never used yet;
  - +100 while a daily window is open.

  Connected MCP workers are added. `ModelRouter` uses this for the whole-task fallback.
- **Agent's own tools:** `route(messages, cwd, "edit", signal)` runs a whole task with the agent's
  own tools (ACP with edit access, or headless) through the per-transport runners
  (`transports.ts`: `runAcp`, `runHeadless`, `workerRunner`).

## 10. Safety rules the router keeps

1. **THE-VEL runs every tool.** Agents are read-only or plan-mode, and their own edit and run
   requests are refused (ACP), switched off (LOCAL-HTTP) or not offered (headless read-only
   flags).
2. **No sign-ins.** THE-VEL never answers a login or setup screen (`SETUP_SCREEN`), never enters
   credentials and never opens the browser (`BROWSER` no-op). A signed-out agent is reported as
   `not signed in` with the agent's own message.
3. **No downloads.** The registry and catalog are used only for agents already installed.
4. **Honest labels.** `answered-by` carries the model the agent *reported* (`modelSource:
   "reported"`) or only the one *requested*. Usage comes from structured fields only. The real
   commands and errors are kept in `tried`.
5. **No hidden windows or leftover processes:**
   - every spawn sets `windowsHide`;
   - in the background the server runs inside one hidden console (`scripts/run-hidden.vbs`), so the
     console programs that agents start don't flash windows;
   - failed probes close their sessions;
   - only proved ACP agents get live sessions.
6. **Allowance thrift:**
   - a proof is kept for 6 h;
   - unavailable agents are not retried before their reset;
   - a resting provider is skipped for the rest of the prompt;
   - pool tests run once per quota group per agent version.

## 11. Settings, state files and API

**State on disk** (all under the user's home folder):

| File | Owner |
|---|---|
| `~/.harness/cli-connections.json` | `Connections`: every agent's proved way, state and tries |
| `~/.harness/model-pool.json` | `ModelPool`: agents, models, tests, windows, changes |
| `~/.harness/agent-help-cache.json` | `agents.ts` help cache |
| `~/.harness/acp-registry.json` | daily registry refresh |
| `~/.harness/data/snapshots/` | snapshots for agents that may act |
| user `settings.json` → `router` | `RouterSettings`: thinking level, `harnessOwnedWrites`, `directAccess` |
| `router-profiles.json` (data folder) | measured latency and success per model, and benchmark priors |

**HTTP** (`routes/router.ts`):

| Endpoint | Purpose |
|---|---|
| `GET/PUT /api/router` | the router view and settings (thinking, owned writes, direct access) |
| `POST /api/router/benchmarks`, `DELETE /api/router/profiles` | benchmark priors, and resetting measured profiles |
| `POST /api/router/scan`, `/scan/test/:id`, `/scan/add` | rescan the device; test one app |
| `GET /api/router/pool`, `POST /pool/refresh`, `/pool/test`, `/pool/paid`, `PUT /pool/settings`, `/pool/window` | the model pool |
| `GET /api/router/cli` | every connection with its tries (the UI's connection list) |
| `POST /api/router/connections/retry` | force every agent to be tried again (spends prompts) |
| `POST /api/router/cli/cooldown/clear` | wake a resting model |
| `/api/bridge/*` | MCP-worker reverse bridge |

**UI:** `packages/web/src/components/RouterSection.tsx` shows the agents, their connections and
rests. `RoutePill.tsx` shows which app and model answered each reply. Picking **Universal Router ·
Auto** in the model picker sets the session's provider to `"router"`.

## 12. Live status on this machine (2026-11-09)

| Connected | Transport |
|---|---|
| GitHub Copilot CLI, Antigravity (agy), Mistral Vibe | CLI-ACP (live sessions kept ready) |
| Codex CLI, vibe | CLI-HEADLESS |

The rest were found and tried, but were blocked by their own account or setup:
- **Not signed in:** Claude Code, auggie, iFlow.
- **Free quota used up:** OpenCode.
- **No auth configured:** Gemini.
- **Withdrawn free model:** Qwen.
- **Own first-run setup not finished:** cline, Freebuff.
- **Never answers the ACP start:** Hermes.

The full list of states and reasons is in `docs/PROJECT_STATUS.md` §3.

End to end (2026-11-08):
1. OpenRouter's free quota was used up, so that provider rested.
2. XingChen took over.
3. agy over ACP proposed `rm -rf` and a new `index.html`.
4. THE-VEL ran both, and the snapshot diff matched.

## 13. Known gaps and next steps

1. **Prompt size per step.** CLI-HEADLESS re-sends the whole transcript every step, and direct
   models get the full retained history. Fix: an earlier compaction threshold for models with small
   allowances, summarizing old tool results, and using ACP or LOCAL-HTTP wherever possible.
2. **Qwen headless.** `--json-schema` is given a file path where Qwen expects JSON text
   ("`--json-schema is not valid JSON: Unexpected token 'C'`"). `waysFromHelp` should know which
   form each flag takes, or try the JSON form even through a shell by using a file reference.
3. **Aider.** Its default model is a withdrawn OpenRouter model, and `--message` runs without a
   console ("No Windows console found"). Give it `--model` from the pool, and a console through
   ConPTY.
4. **Merge pool tests and connection proofs** (§6) to halve the real prompts spent.
5. **Usage for CLI calls.** Only structured agent reports are recorded today. Record a row per CLI
   call even without token counts, so drain is visible.
6. **`allowPaid` is hard-wired to `false`** for direct models (`routes/providers.ts:82`). Connect it
   to the pool's paid permission when paid routing is wanted.
7. **Stale comments.** The `connect.ts` header (see §4) and the `transports.ts` "best first" list
   predate the current ladder.

## 14. Where to start reading

1. `router/index.ts`: the router is a provider.
2. `router/models.ts` `rank` and `run`: how each prompt is routed and failed over.
3. `router/connect.ts` `work` and `tryWay`: how THE-VEL connects an agent by itself.
4. `router/acp-brain.ts` and `acp.ts`: the fastest and most-used way.
5. `agents.ts` `findCliAgents`, `defFromHelp` and `agentEnv`: discovery and the agent sandbox.
6. `router/availability.ts`: why a model was rested.
7. Tests: `packages/server/tests/connect.test.ts`, `more-ways.test.ts`, `acp-brain.test.ts`,
   `acp-registry.test.ts`, `router-session.test.ts`, with fake agents in `tests/fixtures/`.
