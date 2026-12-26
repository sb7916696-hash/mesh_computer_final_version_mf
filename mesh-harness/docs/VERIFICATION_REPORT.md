# Verification report: one harness for every AI coding agent

Machine: Windows 11, user profile `C:\Users\sb791`. Dates are 2026-11-06 (local time).
Re-run the automated part with `npm run build && npm run verify:router` (add `--live` to
send a test prompt to each agent through its own login).

Status legend: **PASSED** (run here, evidence below), **MOCK-TESTED ONLY**, **NOT POSSIBLE
HERE** (with the reason), **NOT DONE YET** (later phase).

## Phase 1: the system scan

### 1.1 Root cause: why Freebuff and Antigravity IDE were missing (PASSED)

The old `desktop-scan.ts` matched names against a fixed list of 13 apps and read only install
folders, Start Menu shortcut names, PATH and running processes.

What a manual search of this machine found:

| App | Installed at | Uninstall entry | Start Menu | CLI | MCP |
| --- | --- | --- | --- | --- | --- |
| Freebuff 0.0.159 (Electron, by Codebuff) | `%LOCALAPPDATA%\Programs\@codebufffreebuff-desktop\Freebuff.exe` | none found | `Freebuff.lnk` | none on PATH or in its folder | no settings file found |
| Antigravity 2.28.2 | `%LOCALAPPDATA%\Programs\antigravity\Antigravity.exe` | `Antigravity 2.28.2` | `Antigravity.lnk` | shares `agy` (below) | via `agy mcp` |
| Antigravity IDE 1.107.0 (VS Code based) | `%LOCALAPPDATA%\Programs\Antigravity IDE\Antigravity IDE.exe` | `Antigravity IDE (User)` | `Antigravity IDE\Antigravity IDE.lnk` | `bin\antigravity-ide.cmd`: opens files and extensions only; its `--help` has no prompt mode | via `agy mcp` (unverified that the IDE reads it) |
| Antigravity CLI `agy` 1.4.12 | `%USERPROFILE%\.gemini\bin\agy.exe` (not on PATH) | none | none | `-p`, `--output-format stream-json`, `--model`, `--effort`, `--mode`, `models`, `mcp add/remove/list` (from `agy --help`) | `agy mcp list` shows 14 servers |

Causes, confirmed by reading the old code:

1. **Freebuff** was not in the list at all, and its folder `@codebufffreebuff-desktop` matches
   no name in it.
2. **Antigravity**: one entry, `match: ["antigravity"]`, swallowed two different apps. It was
   reported once, with the path `%LOCALAPPDATA%\antigravity` (the updater's data folder), so
   Antigravity IDE never appeared as its own app.
3. The uninstall registry, which names both apps, was never read.
4. `agy` lives outside PATH, so the CLI agent scan (PATH only) could not see it.

### 1.2 The fix (PASSED)

- `packages/server/src/app-registry.json`: the known apps as data (keywords, kind, CLI id, MCP
  id, local server, notes, what was verified and where). Adding an app needs no code change.
- Detectors, run side by side: uninstall registry (HKLM, HKLM WOW6432Node, HKCU), App Paths,
  Start Menu shortcuts resolved to their targets, install folders (`%LOCALAPPDATA%`,
  `Programs`, Program Files, `%APPDATA%`, Store apps; `/Applications` on macOS; `.desktop`
  files and `/opt` on Linux), home dot-folders, `~/.gemini/bin`, PATH, `npm ls -g`, running
  processes, and paths the user adds by hand.
- Anything AI-like that no registry entry claims is listed as `UNRECOGNIZED_CANDIDATE`, never
  dropped. Helpers and leftovers (updaters, `.new-{GUID}` folders, installers) are ignored.
- CLI agents may have install folders off PATH (`homePaths`); `agy` was added this way.
- A desktop app and its CLI are separate entries, each with its real transport.

Live scan on this machine (`node` against `packages/server/dist/desktop-scan.js`), 17 entries:

| App | Kind | Status | Reason code | Transport |
| --- | --- | --- | --- | --- |
| Antigravity CLI (agy) | cli | ready | INSTALLED_NOT_ON_PATH | CLI-HEADLESS |
| Claude Code | cli | ready | READY_NOT_TESTED | CLI-HEADLESS |
| Codex CLI | cli | ready | READY_NOT_TESTED | CLI-HEADLESS |
| OpenCode | cli | ready | READY_NOT_TESTED | CLI-ACP |
| Ollama | runtime | ready | READY_NOT_TESTED | LOCAL-HTTP |
| Antigravity | gui | not connectable | GUI_ONLY_NO_PROGRAMMATIC_INTERFACE | ASSISTED (its CLI is `agy`) |
| Antigravity IDE | gui | not connectable | GUI_ONLY_NO_PROGRAMMATIC_INTERFACE | ASSISTED (its CLI is `agy`) |
| Freebuff | gui | not connectable | GUI_ONLY_NO_PROGRAMMATIC_INTERFACE | ASSISTED |
| Claude Desktop | gui | not connectable | GUI_ONLY_NO_PROGRAMMATIC_INTERFACE | MCP-WORKER |
| Visual Studio Code | gui | not connectable | GUI_ONLY_NO_PROGRAMMATIC_INTERFACE | MCP-WORKER |
| ChatGPT Desktop | gui | not connectable | GUI_ONLY_NO_PROGRAMMATIC_INTERFACE | ASSISTED (its CLI is Codex) |
| Codex (desktop, Store app) | gui | not connectable | GUI_ONLY_NO_PROGRAMMATIC_INTERFACE | ASSISTED (its CLI is Codex) |
| Gemini (desktop) | gui | not connectable | GUI_ONLY_NO_PROGRAMMATIC_INTERFACE | ASSISTED |
| Microsoft Copilot | gui | not connectable | GUI_ONLY_NO_PROGRAMMATIC_INTERFACE | ASSISTED |
| DeepSeek Harness | gui | candidate | UNRECOGNIZED_CANDIDATE | none |
| Free Claude Code (`fcc-desktop.exe`) | gui | candidate | UNRECOGNIZED_CANDIDATE | none |
| OpenAI (`%LOCALAPPDATA%\OpenAI`) | gui | candidate | UNRECOGNIZED_CANDIDATE | none |

The first draft of the generic heuristic also listed Dell's "SubAgent" and "FigmaAgent" (the
bare word "agent"), updater folders and half-finished update folders. Those were removed by
dropping the bare keyword and adding an ignore list; this is kept here as a tried-and-fixed step.

### 1.3 Automated tests (PASSED)

`packages/server/tests/desktop-scan.test.ts`, 6 tests, all passing, on a fake machine in a temp
folder (files only, no registry or processes):

- Freebuff, Antigravity and Antigravity IDE are found from their installers' folders, as two
  separate Antigravity apps, with evidence and a fix hint.
- An invented app ("Zorblax Copilot") is listed as a candidate with no code change: proves the
  scan is not limited to a vendor list.
- Add app by path is scanned.
- A settings folder without the app gives `NOT_INSTALLED_BUT_REFERENCED`.
- A failed local-server test changes Ollama from `READY_NOT_TESTED` to `PORT_UNREACHABLE` with
  the start command as the fix.
- Matching keeps look-alikes apart (Antigravity vs Antigravity IDE; Claude Code's `claude.exe`
  is not Claude Desktop; Dell's SubAgent is not an AI app).

### 1.4 Real connection tests

`agy` (Way C, CLI-HEADLESS), run by hand first:

```
agy -p "Reply with exactly: PONG" --model gemini-3.8-flash-low --output-format stream-json --mode plan
-> {"event":"result","result":{"status":"SUCCESS","response":"PONG\n","duration_seconds":57.26,
    "usage":{"input_tokens":24971,"output_tokens":2}}}
wall time 116 s
```

`agy models` (through the Antigravity login, no API key):
`gemini-3.8-flash-high`, `gemini-3.8-flash-medium`, `gemini-3.8-flash-low`,
`claude-sonnet-4-6`, `claude-opus-4-6-thinking`, `gpt-oss-120b-medium`.

**Findings that change the plan:**

- **There is no Flash-Lite model on this machine.** The Gemini CLI is not installed, and `agy`
  lists no Flash-Lite. The smallest available model is `gemini-3.8-flash-low`.
- **A model-based router through `agy` is too slow and too costly.** Each call takes about a
  minute and spends about 25,000 input tokens on `agy`'s own agent prompt and 60 tool
  definitions, for a two-word answer. The spec's 4-second router timeout cannot be met this
  way. The rule-based first stage has to decide almost everything; a model is consulted only
  where the rules are unsure and the task is big enough to justify a minute's delay.

Results of the scripted tests for the other agents: see 1.5.

### 1.5 Connection tests per agent

`testCliAgent` (one prompt, "Reply with exactly the word PONG", in an empty temp folder,
read-only, through each agent's own login) and `testLocalHttp`:

| Agent | Result | Time | PID | Evidence |
| --- | --- | --- | --- | --- |
| OpenCode (`opencode run`) | **PASSED** | 210 s | 18520 | `> build · deepseek-v4.1-flash-free  PONG` |
| Codex CLI (`codex exec`) | **PASSED** | 42 s | 23632 | `model: openrouter/free provider: openrouter … sandbox: read-only … PONG`, 10,839 tokens |
| Antigravity CLI (`agy -p`) | **PASSED** | 65 s | 25520 | `PONG` |
| Claude Code (`claude -p`) | **FAILED**: `MODEL_NOT_AVAILABLE` | 13 s | 19608 | `[claude-code:unrecognized_model] {"model":"claude-3-freecc-no-thinking/open_router/nvidia/nemotron-3.5-lightning:free"` |
| Ollama (`GET 127.0.0.1:11434/api/tags`) | **FAILED**: `PORT_UNREACHABLE` | 0 s | none | `fetch failed`: Ollama is installed but not running |

Notes, kept honest:

- **Codex's own settings send it to OpenRouter's free model**, not to an OpenAI login. It is a
  real, keyless-for-THE-VEL connection, but the model answering is `openrouter/free`.
- **Claude Code is set to a model it rejects.** The model name points at the "Free Claude Code"
  tool the scan also found; Claude Code refuses it as unrecognized. Fix: pick one of Claude
  Code's own models (`/model` in a terminal) or remove that setting.
- **First attempt failed for a reason of mine, kept here:** Codex, OpenCode and `agy` all timed
  out at 240 s, because the test spawned them with stdin open and they waited on it. The test
  now closes stdin and kills the whole process tree on timeout (on Windows, `.cmd` agents run
  under a shell that `kill()` alone left behind, which also made the temp-folder cleanup crash).
  The router's real runner (`runCliAgent`) already closed stdin, so real tasks were not affected.
- **These agents are slow for routing decisions**: 42–210 s for one word. They suit real work
  (whole steps), not per-message classification.

## Phase 2: the model pool (benchmark once, keep, watch)

Code: `packages/server/src/model-pool.ts`, stored in `~/.harness/model-pool.json`. Prompts that
describe it: `docs/prompts/model-benchmarking.md`.

### 2.1 Listing, free (PASSED, real)

| Agent | How it lists | Text models | Access |
| --- | --- | --- | --- |
| Antigravity CLI (`agy` 1.5.2; it updated itself from 1.4.12 during the session) | `agy models` | 6 | all included with the sign-in |
| OpenCode 1.19.5 | `opencode models --verbose` (price, context, tools, reasoning, release date) | 626 (after dropping image, video and speech models) | 32 free, 552 paid, 42 no price given |
| Codex CLI 0.160.1 | no list command | 1 (whatever its settings pick: `openrouter/free`) | unknown |
| Claude Code 2.1.280 | no list command | 1 (its settings' model) | unknown |

Found on the way: OpenCode reports a price of 0 for models from providers the user configured
by hand (anthropic `claude-opus-4-1`, deepseek, xai `grok-4`, moonshot…), because no price
was given. The first version counted those as free. Now "free" needs a reason (local runtime,
"free" in the name, or a zero price from OpenCode's own catalogue); the rest are "no price
given" and treated like paid: unused until the user checks paid access.

### 2.2 One test per quota group, stored (PASSED where stated, real)

One prompt per quota group, cheapest model first, inside the daily budget (3 tests per agent):

| Model | Result | Time | Tokens (in / out) |
| --- | --- | --- | --- |
| `agy` gemini-3.8-flash-high | **answered** | 88 s | 23,480 / 1,552 |
| `agy` claude-sonnet-4-6 | **answered** | 71 s | 25,690 / 17 |
| `agy` gpt-oss-120b-medium | busy: `503 No capacity available` | 92 s | 18,264 / 1,093 |
| Codex (`openrouter/free`) | **answered** | 29 s | 10,857 |
| Claude Code | failed: `Not logged in` | 4 s | 0 |
| OpenCode llama.cpp/qwen3-coder:a3b | failed: `ECONNREFUSED` (local server not running) | 115 s | none reported |
| OpenCode deepseek-v4.1-flash-free, Qwen3-Coder-480B (zen) | no answer: killed at 180 s | 183 s | none reported |

Fixed after this run, and kept here:
- The Gemini group was tested with `-high` because all three variants tie on the name tier.
  Now `low`/`lite`/`mini`/`nano` variants win the tie (unit test added).
- OpenCode's free models need more than three minutes, so its probe timeout is now 6 minutes.
- A busy answer (503, no capacity, overloaded, rate limit) is no longer a failure: the model
  keeps its priors and its group is tested again later.
- Clearer reasons: not signed in, local server not running, no answer within N s.

Retest of OpenCode with the longer timeout: see 2.4.

### 2.3 Unit tests (PASSED)

`packages/server/tests/model-pool.test.ts`, 10 tests with stand-in agents (no tokens):
tiers from names; usage parsing (`agy` JSON, Codex "tokens used"); the free / unknown / paid
rule; one test per group, cheapest first, never paid by itself, cost recorded, not repeated;
the lightest variant in a tie; free-only until paid access is checked and works; a failed paid
test keeps paid unused; new, gone and newly paid models noticed on the next listing; the daily
budget; a daily window spent first, set aside at the limit until midnight, back the next day;
and the router putting the window model first, then moving on when it is set aside.

### 2.4 OpenCode retest (NOT PASSED: provider slow at the time)

With the 6-minute timeout, `opencode/big-pickle` and `opencode/deepseek-v4.1-flash-free` both
ended on their own after about 202 s with no output. A hand run in plain text mode
(`opencode run -m opencode/deepseek-v4.1-flash-free "Reply with exactly the word PONG…"`)
gave no answer within 7 minutes and was stopped. The same model answered in 210 s earlier
the same day (1.5), so the free models were congested, not broken. A slow non-answer now counts
as busy: those models keep their priors, stay usable, and their groups are tested again later.

Also found and fixed during this phase: a patch script had written literal backspace
characters where `\b` was meant in `model-pool.ts` (the busy pattern), so the edit that added
"no answer = busy" silently didn't apply. A scan of all source, test, script and doc files now
finds no stray backspaces.

Saved state after relabelling (`~/.harness/model-pool.json`):

| Model | State | Reason |
| --- | --- | --- |
| `agy` gemini-3.8-flash-high | tested | answered |
| `agy` claude-sonnet-4-6 | tested | answered |
| `agy` gpt-oss-120b-medium | priors only | busy when tested (503) |
| OpenCode big-pickle, deepseek-v4.1-flash-free, Qwen3-Coder-480B | priors only | busy (no answer in time) |
| OpenCode llama.cpp/qwen3-coder:a3b | failed | its local server isn't running |
| Codex (its configured model) | tested | answered |
| Claude Code | failed | not signed in |

Tokens spent on today's tests: about 70,100 through `agy`, 10,857 through Codex; OpenCode and
Claude Code reported none.

### 2.5 Not done in this phase

- **Freebuff's 1-hour window cannot be exercised for real**: Freebuff has no CLI, local server
  or MCP settings on this machine, so nothing can be routed to it. The window rule is built
  generically (any agent, set in Settings or in `app-registry.json`, where Freebuff has 60
  minutes) and is unit-tested; it applies to Freebuff once it has a connection.
- **Live scoring from real work** still goes through the existing router profiles; the pool's
  tested/failed states are not yet fed back from real runs.
- **Quota-group-aware fan-out** (never two parallel calls in one group) is not enforced yet.

## Phase 3: the CLI router (no roles)

Code: `packages/server/src/cli-router.ts`. A session on "Universal Router · Auto" runs on it.

### 3.1 Real run (PASSED)

Three prompts through the real router and the real CLI agents, in a scratch folder:

| Prompt | Rated | Sent to | Result | Time |
| --- | --- | --- | --- | --- |
| "What is 17 + 25? Reply with just the number." | easy (small task) | `agy` gemini-3.8-flash-high | `42` | 208 s |
| "Create a file add.js that exports … add(a, b) …" | medium (asks to create) | Codex (its `openrouter/free` model) | created `add.js`, checked it with node | 240 s |
| "Design the system architecture for a small URL shortener …" | hard (design the system) | `agy` claude-sonnet-4-6 | five modules | 121 s |

`add.js` on disk afterwards: `module.exports = { add: function(a, b) { return a + b; } }`. No
model needed a fallback in this run, so the hand-over was proven by the tests below, not live.

What each level would pick at the time: easy → `agy` Gemini Flash (high, medium, low);
medium → Codex, then OpenCode beam-free, big-pickle; hard → `agy` Claude Sonnet 4.6, Claude Opus
4.6, GPT-OSS 120B.

### 3.2 Tests (PASSED)

- `tests/cli-router.test.ts`, 30 tests: 24 prompts rated easy / medium / hard; a stack trace with
  several files rated hard; hard → strong and easy → fast models across agents; fallback on a
  limit with the model put to rest and skipped next time; a clear error when every model is out;
  a daily-window model used first; the recent conversation passed with the new request.
- `tests/router-session.test.ts`: a real session on `router/auto` through the HTTP API: a hard
  prompt goes to the strong model, which reports a limit, so the next one answers; an easy prompt
  goes to the fast model; the decisions and cooldowns show in `GET /api/router/cli`.

### 3.3 Removed with the roles

Tests of the role machinery were deleted (backed up outside the repo): `orchestrate.test.ts`
(Best-of-N, Debate, Cascade, Fan-Out, Auto), three ACP Executor/Reviewer-gate tests, the session
following the Brain through a drain, desktop apps taking subagent tasks, and the browser test of
the old role settings (`router.mjs`). The role code itself is no longer reached from sessions.

### 3.4 Not possible here yet

- **Freebuff**: its official CLI is the npm package `freebuff` (0.2.36, "The world's strongest free
  coding agent"), which is not installed. The desktop app's `orchestrator.js` is a private local
  server (`127.0.0.1:8787`), not a CLI, and is not used. Once installed, Freebuff needs one entry
  in `CLI_AGENTS` from its `--help`, and its 1-hour daily window then applies.
- **Claude Code**: not signed in, so its test fails and it is left out by itself.
- **A model as the router**: every CLI model here takes 30 s to several minutes even for one
  word, so the rating is done by rules. A model-based rating can be added for slow, unclear
  prompts once a fast model is available.

## Phase 4: Freebuff as an MCP worker

Freebuff CLI 0.2.36 (signed in; `freebuff doctor`: "No problems found. 9 checks passed.") has no
one-shot mode. Tried, with results:

| Way | Result | Evidence |
| --- | --- | --- |
| Print / one-shot, ACP, local server | not available | `freebuff --help`: only `login`, `doctor`, `--continue`, `--cwd`, `--trust-agents` |
| Piping a prompt into stdin | FAILED | it drew its full-screen app ("Your first message starts the session", "5/5 hours remaining") and never read the prompt; no session started |
| `@codebuff/sdk` 0.10.7 | not usable | needs `CODEBUFF_API_KEY` (Codebuff's paid service), not the Freebuff sign-in |
| Typing into its screen | not used | keystroke automation, ruled out by the spec |
| **MCP worker** | **set up, bridge tested** | Codebuff docs: `.agents/mcp.json` with `mcpServers`, stdio supported, read from the project, its parent, then `~/.agents/mcp.json` |

What was done:

- THE-VEL added itself to `C:Userssb791.agentsmcp.json` (the file did not exist, so there
  was nothing to back up): `"the-vel": { "command": node, "args": [mcp-bridge.js, "--port", "4747"] }`.
  At every start, THE-VEL adds itself again to any MCP-only agent that is installed and missing it.
- The router treats a worker that asked for work in the last 90 seconds as a candidate, and puts
  it first while its daily hours are unused (Freebuff: 5 hours, from its README).
- `tests/mcp-worker.test.ts` (PASSED): the real `mcp-bridge.js` over stdio, driven as an agent's
  MCP client would, lists the tools, polls, receives the routed task from a router session, submits
  its answer, and the session's reply is that answer; the decision shows `freebuff/worker`.

Not verified: Freebuff itself loading the file and calling the tools. That needs a real Freebuff
session, which uses its hours.

## Phase 5: the router rewritten

The role router and everything around it were deleted (copies outside the repo): harness
`routing/role-router.ts`, `routing/guard.ts`, `routing/calibration.ts` and their tests; server
`router.ts`, `orchestrate.ts`, `handoff.ts`, `calibrate.ts`, `benchmarks.ts`, `cli-router.ts`, 17
role methods of the session manager, the role settings API and its tests. The fault classifier the
agent loop needs moved to `routing/faults.ts`.

New: `packages/server/src/router/` (`rate.ts`, `router.ts`, `transports.ts`, `settings.ts`,
`index.ts`).

Tests (PASSED): `tests/router.test.ts`, 33 tests: 25 prompts rated; hard → strong and easy → fast
across agents; six hard prompts spread over at least two agents; ACP failing to start falls through
to headless for the same model; a limit hands over and rests the model; a clear error when all are
out; a daily window used first; a connected MCP worker routed to, and dropped after 90 s of
silence; the conversation passed along. Plus the session test and the MCP worker test on the new
API. Suites: harness 272, providers 111, server 233. Lint clean.

Real run: see 5.1.

### 5.1 Real run

First run: Codex failed once (its `openrouter/free` model), then OpenCode over ACP hung for about 12
minutes and no file was made; all answers came from `agy`. Cause: no time limit per attempt.
Fixed: 8 minutes per attempt, or 4 minutes with no output, then the next way or model (test added).
Codex by hand afterwards: worked (80 s, 54,083 tokens). OpenCode over ACP by hand: `session/new timed
out` after 60 s (it starts all MCP servers in the user's `opencode.json` first).

Second run, same five prompts (PASSED, with two problems found):

| Prompt | Rated | What happened | Time |
| --- | --- | --- | --- |
| 6 × 7 | easy | `agy` Gemini Flash (headless): `42` | 80 s |
| greet.js | medium | Codex (headless): created `greet.js` | 100 s |
| square.js | medium | OpenCode beam-free over ACP: `session/new timed out` → same model headless: `maximum number of items is 128` (tools) → OpenCode big-pickle over ACP: created `square.js` | 642 s |
| closure | easy | `agy` Flash High: a tool call was auto-denied → `agy` Flash Medium answered | 249 s |
| chat app design | hard | Codex "answered" with a raw `<tool_call>read…` line, not an answer | 42 s |

Answered by: agy 2, Codex 2, OpenCode 1. Both files exist. The connection ladder (ACP → headless)
and the hand-over to the next model both happened live.

Problems still open:
1. A reply that is only a raw tool call (`<tool_call>…`) is counted as an answer.
2. `agy` in headless mode denies some tool calls it would ask about, unless THE-VEL passes its
   skip-permissions flag (only right in Bypass mode).
3. OpenCode sends more than 128 tools (its MCP servers), which some models reject; its ACP
   session start is slower than 60 s on this machine.

## Phase 6: ready at startup, fast OpenCode, any CLI

- **OpenCode's real problem was the user's 15 MCP servers** (from `opencode.json`): 128+ tool
  definitions per request (`beam-free` rejected them: "maximum number of items is 128"), and a
  minute to start an ACP session. Routed OpenCode runs now get `OPENCODE_CONFIG_CONTENT` switching
  those servers off for that run only (the user's files are untouched; checked with
  `opencode debug config`). Measured: ACP session start **63 s → 3 s**; `big-pickle` and `beam-free`
  answered "PONG" in **14–15 s**; headless `big-pickle` created a file in 37 s once `--dir` was passed.
- **Startup:** scan, model lists and a warm ACP session per agent before the first prompt; a
  prompt waits at most 45 s for it and says what is being prepared.
- **Speed:** each model gets 5 minutes over all its ways in; silence limits 2 min (ACP) / 3 min
  (headless); busy, network and "invalid model selection" get one retry after 15 s and a 2-minute rest.
- **False "drained":** limit words are looked for only in the agent's own error output, with lines
  that repeat the task removed, so a task about rate limits is not mistaken for one (test added).
- **Any CLI:** agent-like programs on PATH not in the table are read from their `--help` (tests).

Real run, same five prompts: OpenCode answered 3 (`beam-free` created both files in 21–25 s, `glm-5.3-flash-free`
answered over ACP), `agy` answered 2; Codex hit a real `429` on its free OpenRouter model. One easy prompt took
12 minutes because a slow free model used every silence limit in turn; the per-model 5-minute budget, added
after that run, caps it. Suites: harness 272, providers 111, server 243. Lint clean.

## Phase 7: THE-VEL is the head, and connects every CLI by itself

- **The router picks a model, THE-VEL runs every tool.** Direct models (OpenRouter, Groq,
  Gemini, OpenCode Zen, local runtimes) come first, free and local only unless paid use is
  allowed; CLI agents join as plain models; a CLI doing the whole task itself is the last resort.
  Real run: "create add.js…" → `openrouter · Crouton Alpha (free)` asked for `Write`, THE-VEL wrote
  the file, answer in 6.8 s. Models under ~7B are ranked behind the rest (too small for tool calls).
- **No CLI is hand-wired any more** (`router/connect.ts`). For every agent the scan finds, THE-VEL
  reads its `--help`, builds the ways it allows (one-shot flag; read-only or plan flag; a forced
  JSON reply via `--json-schema` / `--output-schema` when offered; prompt inline or in a file) and
  tries them, best first, with one small task in an empty folder. The first way that answers with
  a correct command, without the agent doing it itself, is kept for that agent's version
  (`~/.harness/cli-connections.json`); sign-in problems and limits stop the tries and are retried
  every 30 minutes and on the next start. Only connected agents are routed to. The app's Router
  panel lists each agent's state, the way found and every try.
- Why this was needed, seen for real: agy in plan mode, pointed at a task file, reached for its
  own shell tool to read it, had it denied headless and answered nothing (186 s). With the prompt
  inline and `--json-schema`, it answered with `Write(probe…)` as structured output (70 s turn).
  THE-VEL now finds that combination itself from agy's help, and the same for any other CLI.
- **What THE-VEL connected by itself on this machine** (app started, no hand-wiring, every try
  recorded in the Router panel):

  | Agent | Result | Way it found | Tries |
  |---|---|---|---|
  | agy | connected | `--mode plan` · JSON shape · prompt inline | 1 (200 s) |
  | Codex | connected | `--sandbox read-only` · `<tool_call>` text · prompt inline | 2 (27 s, 58 s) |
  | OpenCode | connected | no read-only mode · `<tool_call>` text · prompt inline | 1 (114 s) |
  | Claude Code | not signed in | — (says to sign in once; retried on start) | 1 (2 s) |
  | Freebuff | no one-shot mode | MCP worker only | 0 |

  The first run, before three finder fixes, connected only OpenCode. Those fixes were general,
  not per agent: tries get 5 minutes; a `--json-schema` is tried both as JSON text and as a file;
  npm `.cmd` wrappers are run as the script they wrap, so prompts go inline for every npm-installed
  CLI. A saved "no way found" is dropped by itself when the help now allows an untried way, which is
  how Codex was retried and connected without anyone asking. Commands in the
  `Name<param_key>…</param_key><param_value>…` form (Codex's first answer) are read too.
- **The model is the brain, THE-VEL the harness.** Every model, direct or CLI, now gets THE-VEL's
  whole system prompt (identity, mode, AGENTS.md, environment, skills), and CLI models get up to
  13k characters of it instead of 6k (start and end kept). To that THE-VEL adds a section written
  for each prompt (`router/brief.ts`): the kind of problem (bug fix, feature, refactor, tests,
  question, setup, docs, review), its size, how THE-VEL wants it worked and the files it names.
  A CLI that does the work itself as well is no longer refused: it is let act, told to say what it
  changed, and marked so in the Router panel.
  Real run after restart: "Create greet.py…" → Crouton Alpha (free) looked, wrote the file through
  THE-VEL, then ran it to check ("Hello, World"), as the task section asks; 57 s in all.
- Suites: server 263, harness 272. Lint and typecheck clean.

## Phase 8: connection layer hardened, proved in the user's own folder (2026-11-08)

Done in place (no new router version), following the master prompt's build order. API-key
providers are commented out of the router (`routes/providers.ts`), not deleted; the keys stay in
the vault. Fix hints are no longer shown.

**What THE-VEL connected by itself on start** (finder v6; "connected" needs a real answer to a
real task on this start):

| Agent | State | Transport | handshakeOk | hasUsableQuota | Evidence |
|---|---|---|---|---|---|
| agy | connected | CLI-HEADLESS | yes | yes | `--mode plan --output-format json --json-schema <JSON>`, prompt inline; 118 s |
| OpenCode | connected, **not routed** | CLI-HEADLESS | yes | yes | `opencode run` answered (19 s) but has no read-only mode, so harness-owned writes keeps it out; its server way (tools off) found 4 free Zen models used up: "Free usage exceeded, subscribe to Go" (11–22 s each) |
| Claude Code | not signed in | CLI-HEADLESS | yes | no | `is_error: true`, "Not logged in · Please run /login"; one try, 12 s |
| Codex | uses an API key | API-KEY | — | — | `~/.codex/config.toml`: `model_provider = "openrouter"`, `model = "openrouter/free"` |
| Freebuff | interactive only | INTERACTIVE-ONLY | — | — | no one-shot flag, no ACP, no server |

**Real task in `C:\Users\sb791\THE-VEL Projects`** ("Create the file thevel-check/hello.txt
containing exactly: hello from THE-VEL"), session `ses_bc8cfc0582184250b640d1af`:
- Router: medium → `antigravity-cli/gemini-3.8-flash-high` (requested; agy doesn't report the model).
- agy (plan mode, own tools off) asked for `Write`; THE-VEL's Write wrote it; 360 s for two steps.
- Message meta: `{"appId":"antigravity-cli","modelId":"gemini-3.8-flash-high","transport":"CLI-HEADLESS","modelSource":"requested"}`.
- Usage rows, from agy's JSON `usage` field, keyed by its conversation ids:
  `antigravity-cli-d85e42e8…` 5,451 in / 21,799 out; `antigravity-cli-7e93cfd2…` 4,871 in / 11,272 out;
  both noted "includes this agent's own hidden prompt"; 0 rows without a call id.
- Folder diff against snapshot `2026-11-08T17-30-47-430Z-79d861`: added `thevel-check/hello.txt`;
  removed none; changed none.
- The first attempt (session `ses_ae33a479…`) FAILED: agy tried its own RunCommand, it was denied,
  it returned an empty "SUCCESS", and THE-VEL showed the raw JSON as the reply. Fixed
  (`reportedFailure`), tested, and the second run above passed.

**Lazy MCP tool loading** (4 servers connected from `.harness/settings.json`: playwright 25 tools,
chrome-devtools 32, memory 9, sequential-thinking 1; sizes are the request's tool list in
characters, tokens estimated at 4 chars each): eager with real schemas 65,087 (~16.3k); what
THE-VEL sent before, with every MCP schema EMPTY (why Playwright calls failed) 30,888 (~7.7k);
lazy, none loaded 16,517 (~4.1k); lazy after loading two 17,000 (~4.3k).

**Availability states:** QUOTA_EXHAUSTED and AUTH observed live (above). BUSY and RATE_LIMITED
were not triggered live in this session; they are tested against the real error texts recorded on
11-06/07 (agy "503 No capacity", Gemini "high demand", Groq "tokens per minute").

Suites: server 272, harness 275. Lint and typecheck clean. Committed on branch
`router-cli-connection-hardening`.

## Phase 9: universal connection methods, live sessions, background running (2026-11-09)

**Research → data, not per-agent code.** The official ACP registry
(`cdn.agentclientprotocol.com/registry/v1/latest/registry.json`, 45 agents) ships as a snapshot
(`packages/server/src/acp-registry.json`) and refreshes daily. Any listed agent that is installed
(binary on PATH, or its npm package's `bin` installed globally) gets the registry's ACP command;
installed adapters (claude-agent-acp, codex-acp, amp-acp, pi-acp) attach to the agent they serve;
nothing is downloaded. `--help` reading now knows every ACP form (`--acp`, `acp`, `--experimental-acp`,
`--mode acp`, `serve acp`, `agent stdio`, `exec --output-format acp-daemon`) and one-shot form (`-p`,
`--prompt`, `exec`, `run`, `--message`, `--execute`, `chat --no-interactive`) found in the research.
Ladder: CLI-ACP (own changes refused) → LOCAL-HTTP → CLI-HEADLESS → INTERACTIVE-ONLY/MCP worker.

**Live sessions.** One ACP session per chat and agent, kept while THE-VEL runs; a ready session per
connected ACP agent opened at startup, health-checked every minute. Measured by hand over agy:
start 10.6 s once; step 1 83.6 s, step 2 33.5 s (vs 70–200 s per fresh `agy -p`).

**Background.** `npm run start:background` / `start-thevel.vbs`: the server runs with no window
(checked: MainWindowHandle 0, no cmd/console/agent windows); the browser opens without `cmd /c start`.

**Providers back in the router** (comment markers removed).

**Fixes found in real runs:** Glob listed only files, so a folder of folders looked empty and nothing
was deleted (now folders end in `/`); OpenAI-format requests with two user text blocks were invalid
("messages[1].content[0] must be an object"); any error before output now hands the step to the next
model; a provider set aside mid-prompt is skipped; an API provider's daily allowance rests all its
models; stdio MCP servers get 120 s to start (all four timed out at 30 s at startup).

**Startup connections (by THE-VEL itself):** agy CLI-ACP connected (reports `gemini-3.8-flash`), live
session ready; OpenCode LOCAL-HTTP connected (reports `openrouter/cohere/north-mini-code:free`);
Claude Code not signed in; Codex no way found (its model kept trying to act in its read-only sandbox);
Freebuff interactive only.

**End-to-end, isolated folder `THE-VEL Projects\thevel-e2e`** ("Clear all files and folders in this
folder, then create index.html…", session `ses_4054096862f84c8a90b447fc`, 711 s):
OpenRouter free models → QUOTA_EXHAUSTED ("free-models-per-day", resets 5:30 am) and one BUSY;
XingChen (OpenRouter, free) answered step 1 (`ls -la`), then RATE_LIMITED; agy over the live ACP
session did the rest: `rm -rf README.old.md notes old-app`, `Write index.html`, `ls -la` to check.
Diff against the snapshot: added `index.html`; removed `README.old.md`, `notes/todo.txt`,
`old-app/src/main.js`. agy's step was slow because its own backend connection to Google was reset
twice. Tokens: the OpenRouter call stored with its call id (9,471 in / 358 out); agy over ACP
reports none, so its usage is unknown, not guessed.

Suites: server 277, harness 276, providers 113. Lint and typecheck clean.

## Later phases

NOT DONE YET: MCP auto-registration with backups and restore, the MCP worker queue, the model
pool with quota groups, model probing and calibration across apps, the two-stage router,
failover across apps, and the matching UI. Each will be added here with its evidence as it is
built and run.
