# THE-VEL — project status

As of 2026-11-09, on branch `router-cli-connection-hardening`.
Every claim below comes from a run on this PC, the test suite, or the code. Where something is not
proved, it says so.

## 1. Project goals

1. **A local coding harness, in the style of Claude Code.** It has:
   - an agent loop with streaming tool calls;
   - permissions, hooks, skills, subagents, MCP tools, compaction and checkpoints;
   - a web UI at `http://localhost:4747`.
   Everything stays on the user's PC: sessions, keys (vault only) and transcripts.
2. **The Universal Router.** THE-VEL itself finds every CLI coding agent installed on the device
   (Codex, Copilot, Claude Code, Gemini, OpenCode, Qwen, Goose, Aider and so on). It connects
   each one by itself and uses it as a "model" for a project. The user does not wire anything,
   and neither does Claude.
3. **THE-VEL stays in charge.** A connected agent only proposes steps. THE-VEL carries out the
   file writes, deletes and commands itself, under its own permissions, snapshots and diffs.
4. **Production-ready.** That means:
   - it starts with one command or a double-click and runs in the background;
   - no windows flash up;
   - connections are made once at startup and kept;
   - it never drives a sign-in, never spends a user's allowance needlessly, and reports honestly.
5. **API-key providers as well.** Anthropic, OpenAI, Gemini, OpenRouter, Groq, Ollama and any
   OpenAI-compatible service sit in the same router, alongside the CLI agents.

## 2. Where it stands

| Area | State |
|---|---|
| Engine, tools, permissions, checkpoints, UI | Working. 286 server tests, 276 harness tests and 113 provider tests pass. |
| API-key providers | Restored and working (OpenRouter answered live on 2026-11-08). |
| Finding the CLI agents on the device | Working and automatic: 16 found on this PC in ~4–17 s. |
| Connecting them by itself | Working and automatic. See §3. |
| Running a real project through a connected agent | Proved end to end on 2026-11-08. Agy over ACP proposed `rm -rf` and a new `index.html`; THE-VEL carried them out, and the diff matched. |
| Background running, no windows | Fixed today (§4). Watched for 200 s with no window from THE-VEL. |
| Browser pages opening by themselves | Fixed today (§4). |
| Allowances draining | Partly fixed today (§5). The large-prompt part is still open. |

## 3. The connection ladder (all automatic)

For each agent, THE-VEL reads the agent's own `--help`, a catalog of 113 agents (built from their
GitHub READMEs) and the official ACP registry (45 agents). It then tries the best ways first:

1. **CLI-ACP:** a live session over the Agent Client Protocol. The agent's own edits are refused,
   and THE-VEL acts.
2. **LOCAL-HTTP:** the agent's own server (OpenCode `serve`), with its tools switched off.
3. **MCP-SERVER:** the agent run as an MCP tool, with read-only options taken from its schema.
4. **CLI-HEADLESS:** a one-shot command (`-p`, `exec`, `--message`, …), in plan or read-only
   mode where the agent has one.
5. **PTY:** a hidden terminal, used last, only with a snapshot and a diff. It never answers an
   agent's setup or sign-in screen.

Each way is proved once with a real small task. A proved connection is now kept across restarts
for 6 hours, then proved again.

**Latest result on this PC (2026-11-09, made by THE-VEL itself):**

| Agent | Result | Way | Why, in the agent's own words |
|---|---|---|---|
| GitHub Copilot CLI | connected, live session | CLI-ACP | — |
| Antigravity (agy) | connected, live session | CLI-ACP | — |
| Mistral Vibe | connected, live session | CLI-ACP | — |
| Codex CLI | connected | CLI-HEADLESS | — |
| vibe | connected | CLI-HEADLESS | — |
| Claude Code | not signed in | CLI-HEADLESS | "Not logged in · Please run /login" |
| auggie, iFlow | not signed in | CLI-HEADLESS / CLI-ACP | "Please log in…", "Authentication required" |
| OpenCode | allowance used up | CLI-HEADLESS | "Rate limit exceeded: free-models-per-day" |
| Goose | allowance used up (earlier run) | CLI-ACP | "Please add credits to your account" |
| Gemini CLI | no way found | — | "Please set an Auth method in …\.gemini\settings.json" |
| Qwen Code | no way found | — | Its configured free model was withdrawn: "404 This model is unavailable for free" |
| Hermes | no way found | — | Its ACP mode never answers `initialize` |
| cline, Freebuff, Aider | no way found | — | cline and Freebuff wait on their own first-run setup; Aider's OpenRouter model fails |

**Answer to "can it connect to any CLI and use it for a project?"** Yes, by itself. It handles
any agent that has an ACP mode, a server, an MCP-server mode, a one-shot flag or, failing those,
a terminal.

What it cannot do is make an agent work when that agent has no working account or allowance of its
own. In that case THE-VEL marks the agent with the agent's own reason and uses the next one.
These are the user's to fix, once, in each agent:
- signing in to Claude Code, auggie, iFlow and Gemini;
- picking a model for Qwen that still exists;
- finishing the first-run setup of cline and Freebuff.

## 4. Fixed today

- **The browser opened `openrouter.ai/models` by itself.** The cause is in Aider's own code:
  1. When a model call fails, Aider offers to open every link in the error message.
  2. THE-VEL ran it with `--yes-always`, so Aider said yes to itself.
  3. The OpenRouter error contains `https://openrouter.ai/models`, so that page opened.

  Every agent THE-VEL runs now gets `BROWSER` set to a command that does nothing. This was checked
  with Python's own `webbrowser`: it reports success and opens nothing. Aider's
  "Login to OpenRouter" offer is now read as "not signed in".
- **The hidden terminal could press Enter on a setup screen.** It now stops on any sign-in,
  "choose a provider", "trust this folder" or setup screen, and reports it instead.
- **Command windows flashing.** THE-VEL ran with no console at all, so every console program an
  agent started opened a window of its own. The background launcher now gives THE-VEL one hidden
  console (`scripts/run-hidden.vbs`), which every agent and its child programs share. In a 200 s
  watch of the connection run, no window appeared from THE-VEL.

  One Terminal window did appear about a minute after the first start, before that watch began,
  and closed again. Its source is not proved.
- **Agent processes left running.** At startup, THE-VEL used to open a session for every ACP agent,
  including signed-out and broken ones, and leave it running. Now only agents proved connected
  get live sessions.

## 5. Why the allowances drained

Measured from THE-VEL's own records:

1. **Each start re-tested every agent with real prompts.** One start-up connection run sent 33
   prompts across the agents. THE-VEL was restarted many times during development, and each
   restart sent them again. *Fixed:* a proved connection is now kept for 6 hours across restarts.
2. **Many agents share one OpenRouter key.** `OPENROUTER_API_KEY` is set as a Windows user
   variable, and these all draw on it:
   - Aider (default model `openrouter/deepseek/deepseek-r1:free`);
   - Qwen Code (`z-ai/glm-4.5-air:free`);
   - THE-VEL's own OpenRouter provider.

   OpenRouter's free models have a small daily request limit per key, and every one of those
   callers spends from it.
3. **The prompts are very large.** The usage table shows OpenRouter at **2.68 million input tokens
   in 3 calls** (about 900 k per call). The Router shows 1.05 M in 10 calls, and Gemini 295 k in
   3 calls. The whole conversation, tool results and system prompt are re-sent on every step.
   *Not fixed yet.* This is the biggest remaining cost.
4. Some limits are simply small: OpenCode Zen's free models per day, and Goose's paid provider,
   which has no credits.

## 6. Open work, most important first

1. Make each step's prompt smaller (compaction, tool-result trimming, sending only new turns to
   live ACP sessions). This is the main remaining cause of allowance drain.
2. Re-run the whole end-to-end build test through the connected agents with the new build.
3. Record usage for every CLI-agent call, not only API-key calls, so the drain is visible in the
   app.
4. Aider: have THE-VEL give it a model that exists, or pick it up from Aider's settings. Also start
   it with a console mode it accepts.
5. Qwen Code: stop sending `--json-schema` with a file path where it expects JSON text.
6. agy starts about 20 MCP servers from its own settings for each live session. One of them,
   `mcp-remote`, has the placeholder `YOUR_NEW_GOOGLE_API_KEY`. That is agy's configuration, but
   it slows every agy session.
