# THE-VEL

A local-first, Claude-Code-style coding-agent harness with an OpenCode-inspired web UI and a
pluggable model-provider layer. One command starts the server, serves the built UI, and opens the
browser:

```bash
npm install
npm start
# → http://localhost:4747
```

THE-VEL runs entirely on your machine. Sessions, transcripts, checkpoints, and provider
secrets stay local. It never sends telemetry, and it only contacts a model provider or an MCP server
that you configure.

- **Engine** — an autonomous agent loop with a provider-neutral transcript, streaming tool calls,
  permissions, hooks, skills, subagents, MCP tools, context compaction, and turn checkpoints.
- **Providers** — Anthropic's models are listed from the start. Add a key for it, or for OpenAI,
  Google Gemini, OpenRouter, Z.ai/GLM, a local Ollama, or any OpenAI-compatible service, and
  that provider's real models appear.
- **UI** — a React app served by the same Fastify process at `/`, with live SSE streaming.
- **Security** — loopback-first binding, Host/Origin checks, optional bearer auth, an OS-keyring or
  AES-256-GCM vault, secret redaction, child-process env sanitizing, SSRF guards, and sensitive-file
  rules.

## Requirements

- Node.js **22 or newer** (the repo is developed on Node 24).
- npm 10+ (workspaces).
- Windows, macOS, or Linux. `better-sqlite3` ships prebuilt binaries for common platforms.

## Quick start

```bash
git clone <this-repo> harness-studio
cd harness-studio
npm install
npm start
```

You don't need Visual Studio or any other compiler. The Browser panel also needs Chromium, a
one-time download of about 150 MB:

```bash
npx playwright install chromium
```

`npm start` builds the workspace only when an output is missing, then launches
`packages/server/dist/start.js` with the built UI at `packages/web/dist` and opens
`http://localhost:4747`. Stop it with `Ctrl+C`.

Useful environment variables:

| Variable | Purpose |
|---|---|
| `HARNESS_PORT` | Port for `npm start` (default `4747`). |
| `HARNESS_WORKSPACE` | Directory the agent operates on (default: the directory you run `npm start` from). |
| `HARNESS_NO_OPEN=1` | Do not launch a browser (CI, remote shells). |
| `HARNESS_DATA_DIR` | App-data root for `harness.db` and the vault. |
| `HARNESS_VAULT_PASSPHRASE` | Enables the encrypted-file vault when no OS keyring is available. |

## Universal Router

Settings → Universal Router gives each role a ranked list of apps, and each app a ranked list
of models (Gemini: Argon, then Pro, then Flash). The Brain runs the session, Executor and
Coding run subagents, the Assistant runs read-only ones. When a model runs out of credit, its
app moves to its next model; with "Rank by scores" on, a role whose app is down to a weaker
model goes to whichever app now scores best for it. The run carries on with the whole
conversation. "Simulate limit reached" lets you watch it happen.

Each model has a thinking level (low, medium, high, or auto from the task and the project's
stack), and the tab shows what the project is built in.

While the router is on, "Universal Router · Auto" is in the model picker: a session on it always
runs on whatever is Brain now.

With no API key, coding CLIs do the work with their own logins: the scan finds Claude Code,
Codex, Gemini CLI, Cursor Agent, Copilot CLI, Aider, OpenCode, Goose, Amp, Droid, Crush and Qwen
Code, checks each one's help for the flags it needs, and adds the ready ones to the router by
itself (on start too). They take subagent tasks, with as much access as the session's mode
allows: read-only in Ask mode, file edits in Auto-Edit, everything in Bypass.

Pick how models work together: Auto (the default), Specialist, Fan-Out, Best-of-N with a judge,
Cascade, Debate, or one pinned model. **Calibrate models** runs nine short graded tasks on each model
(coding checked by hidden tests in a locked-down Node process, tool calls, reasoning, exact JSON)
and blends the results with your `~/.harness/model-benchmarks.json` and what THE-VEL measures in
real use. A model that is busy, unreachable or out of credit hands over at once, waits a doubling
backoff, and gets one more try when it is over.

Desktop apps work over MCP: add THE-VEL to Claude Desktop (one click) or Antigravity, set a model's
provider to "desktop app (MCP)", and ask the app to work on THE-VEL's tasks. The app takes
subagent tasks, does them with the model you picked in the app, and hands back the answer.

## Where things are kept

Everything that applies across folders is in one global folder, `~/.harness`
(`C:\Users\<you>\.harness` on Windows): `settings.json` with providers, MCP servers and
hooks, then `skills/`, `agents/`, `commands/`, `plugins/`, `output-styles/`, `projects/`
(the agent's notes per project) and `data/` (sessions and checkpoints). API keys stay in your
system's secure key store. Your project's own files stay in the folder you chose.

## Using the CLI

The `thevel` bin is linked by `npm install` (`harness` still works as an alias):

```bash
npx thevel doctor                           # environment self-check
npx thevel run "fix the failing test" --provider openrouter --model <id>
npx thevel                                  # interactive session
npx thevel -p "summarize this repo"         # print the answer and exit
npx thevel --continue                       # pick up the last session here
npx thevel bg "run the full test suite"     # run in the background; bg list, logs, stop
npx thevel trust                            # approve this folder's hooks, MCP servers and rules
npx thevel mcp list                         # manage MCP servers
npx thevel plugin browse                    # find and install plugins
npx thevel revert <sessionId> <ckptId>      # restore files to a checkpoint
```

`thevel run` uses the key from `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`,
`OPENROUTER_API_KEY` or `ZAI_API_KEY`, or else the one saved in Settings → Providers. Without
`--provider` it uses the first provider with a key, or Anthropic if there are none, which then
asks you for a key. Run `npx thevel --help` for the full list of options.

## Adding things without editing files

Everything is in **Settings** (Ctrl+,):

| Tab | What you can add |
|---|---|
| **Providers** | A directory of 50+ model services, or any OpenAI-format service by address. Paste a key and it checks it |
| **Connectors** | Remote services such as GitHub, Linear and Notion. Sign in on their own page, or use a token |
| **MCP** | Any MCP server by command or address, with tokens kept in your credential store |
| **Skills** | From a folder or a git address, or write one in place |
| **Plugins** | From a folder, a git address or a marketplace |
| **Hooks** | Start from a template, or run a command, call an address, or ask the model |
| **Schedules** | Run a prompt on a schedule while the app is open |
| **Import** | Bring over an existing Claude Code setup |

Skills, commands and agents in `~/.claude` are read automatically. See
[docs/claude-code-compat.md](docs/claude-code-compat.md) for what works and what is not built yet.

The terminal (Ctrl+\`) and the browser open from the header, below the conversation.

## Adding a provider key

Open **Settings → Providers** in the UI, paste the key, and save. Keys are written to the vault under
`provider:<id>` and are never returned to the browser after saving (the UI only sees a hint such as
`sk-…abcd`). You can also use the API:

```bash
curl -X POST http://localhost:4747/api/vault/keys \
  -H "Content-Type: application/json" \
  -d '{"keyId":"provider:anthropic","value":"sk-ant-..."}'
```

Ollama runs on your own machine, so it needs no key. Custom OpenAI-compatible profiles are declared in
`.harness/settings.json` — see [docs/config.md](docs/config.md).

## Development

```bash
npm run build          # shared → providers → every workspace
npm test               # build + unit/integration tests for all workspaces
npm run doctor         # 11 infrastructure checks (Phase 0 gate)
npm run verify:harness # end-to-end harness verification (12 checks)
npm run test:security  # Phase 8 security suite (serial)
npm run test:e2e       # real browser through the UI
npm run lint           # ESLint
npm run check:directory  # do the provider and connector addresses still answer? (uses the network)
```

The web app can also be developed against the API with Vite:

```bash
npm run dev:web        # Vite dev server; proxy /api to 127.0.0.1:4747
npm start              # in a second terminal, for the API + built UI
```

## Layout

```text
packages/
  shared/      zod schemas + provider-neutral types
  providers/   model adapters, model catalog, SSE parsing, tool normalization
  harness/     agent loop, tools, permissions, hooks, sessions, MCP, CLI
  server/      Fastify HTTP/SSE API, vault, SQLite, static UI serving
  web/         React UI (OpenCode-inspired layout)
docs/          audit, specs, architecture, providers, config, security, progress
scripts/       start/doctor/verification helpers
```

## Documentation

- [docs/architecture.md](docs/architecture.md) — process model, agent loop, storage, streaming.
- [docs/providers.md](docs/providers.md) — adapters, model catalog, adding a provider.
- [docs/config.md](docs/config.md) — settings files, permissions, hooks, MCP, custom providers.
- [docs/security-report.md](docs/security-report.md) — Phase 8 controls and evidence.
- [docs/claude-code-compat.md](docs/claude-code-compat.md) — what works, and what is not built yet.
- [docs/parity-report.md](docs/parity-report.md) — harness verification checks.
- [docs/progress.md](docs/progress.md) — phase-by-phase delivery log.
- [docs/spec/](docs/spec/) — the clean-room behavioral specifications.

## Clean-room statement

This project is an original implementation. No source code, prompt text, or internal strings were
copied from `@anthropic-ai/claude-code` or OpenCode. Public behavior was observed through documented
interfaces and black-box probing, specified in `docs/spec/` first, and implemented from those specs.
See `docs/clean-room.md` for the process and the allowed-source list.
