# Claude Code compatibility

THE-VEL is an original implementation. It was built from Claude Code's public
documentation, its documented config formats and its `--help` output. The
`claude.exe` binary is proprietary (see its `LICENSE.md`) and was not decompiled
or unpacked, and no code or prompt text was taken from it.

**It is not a complete clone.** The lists below say what works and what does not.

## Works

"Live" means it ran against a real model or real service through the real app or CLI.
"Browser" means a real browser clicked through the real UI, against stand-in services that only tests can use.
"Automated" means it is covered by tests only.

| Area | What THE-VEL does | Checked |
|---|---|---|
| Models | Anthropic's models are listed from the start. Every other provider's real models appear once its key is added | Live: Gemini, OpenRouter list |
| Adding providers | A directory of 50+ in Settings → Providers, plus any OpenAI-format service by address | Browser |
| Connectors | A directory of remote services in Settings → Connectors. Sign in on the service's own page, or use an access token | Browser, with a stand-in OAuth service. No real account was signed in to |
| Skills | `SKILL.md` folders and packs, `/skill-name`, `~/.claude/skills` read automatically; add from a folder, a git address, or write one in place | Live, except the git address (automated checks only) |
| Slash commands | `.md` commands with `$ARGUMENTS`, `$1`–`$9`, `@file`; plugin commands are `/plugin:command` | Automated |
| Subagents | `.md` definitions and the Task tool | Live |
| Hooks | Command, http, `prompt` and `agent` hooks; 23 events, including `PermissionRequest`, `Setup`, `InstructionsLoaded`, `ConfigChange`, worktree, elicitation and subagent-finish events; the documented settings, stdin and output formats; exit code 2; ready-made starting points in Settings | Live for the original events, automated for the rest |
| Plugins | The `.claude-plugin` layout; install from a folder, https URL or `name@marketplace`; enable, disable, remove; `userConfig` options; `thevel plugin validate`; `thevel plugin eval` with its case and grader files | Live, options in the browser. Eval against an injected runner, not a paid model run |
| LSP | One `Lsp` tool (diagnostics, hover, definition, references, workspace symbols) over stdio language servers: built-in entries, plugin `.lsp.json`, user and project `lspServers` | Automated: framing, config merging and tool output. No language server was installed here, so no real server answered |
| Marketplaces | Add from a folder, URL or `owner/repo`; browse and install, including catalogs already in `~/.claude` | Live |
| MCP | stdio, streamable HTTP, SSE and WebSocket servers, OAuth sign-in, tools and prompts, `.mcp.json` shape | Live: stdio and HTTP. OAuth in the browser. SSE, WebSocket and prompts automated or unverified |
| Import | Settings → Import copies MCP servers, hooks, permission rules, memory and plugins. Credentials move to the vault | Automated |
| Global folder | `~/.harness`: settings, providers, MCP servers, skills, agents, commands, plugins, per-project memory, sessions. Available in every folder, like Claude Code's `~/.claude` | Live |
| Working in a folder | Choose or create a folder in the app; it stays selected after a restart, and starting from THE-VEL's own folder doesn't make that the workspace | Live |
| Messages during a run | Type and send while it works. The agent reads them when its running tools finish, and any left when the run ends go out in order. Stop ends the run and sends what's queued. A queued message can be taken back with its button, or Up from the first line, which puts them in the input box | Live; Up in the browser, with a stand-in model |
| Commands during a run | A `/command` or `!command` typed during a run is queued, listed as "after this run", and run when the run ends, one at a time in the order typed. One nothing would run is refused as you type it. `/model` doesn't wait: the run's next request uses the new model | Automated and browser, with a stand-in model |
| Shell mode | `!command` runs it in the workspace without asking, as it's your own command, adds its output to the conversation, and the agent responds. `Ctrl+B` and Stop work on it | Automated and browser, with a stand-in model |
| Sending now | `Ctrl+Enter` sends queued messages and your draft at once. A running command moves to the background, along with any more from the same step, and the agent reads them in the same run. If nothing can move, or a `!command` is queued ahead of them, the run is interrupted and they go next | Automated and browser, with a stand-in model |
| Commands left running by a `-p` or `bg` run | The run prints its result, then stays open until they end, stopping any that reach 10 minutes. A subagent's background commands end with its run | Automated: the wait and the limit, not a whole `-p` run |
| What's running | Click Working to see each step and result, and any background process, with a Stop button | Live |
| Moving a command to the background | A foreground command that reaches its timeout moves to the background and the result says so, unless it starts with `sleep` (or `Start-Sleep`). `Ctrl+B` moves a running one by hand. `THEVEL_DISABLE_BACKGROUND_TASKS=1` turns both off | Automated and browser, with a stand-in model |
| Bash on Windows | Runs in Git Bash when it's installed, so `ls`, `tail` and `rm` work, as Claude Code does; otherwise PowerShell (`pwsh`, then the one in Windows), and `cmd.exe` only if neither is there. The model is told which | Git Bash live. PowerShell 5.1 with real commands, automated; PowerShell 7 wasn't installed here, so only choosing it is tested |
| System scan (THE-VEL's own) | Finds AI apps and coding agents from the uninstall registry, App Paths, Start Menu shortcuts, install and config folders, PATH, npm globals and processes, matched against `app-registry.json`; unknown AI-like apps are listed as candidates. Each shows its transport, status, reason code, fix and evidence; Test connection sends one prompt through the agent's own login. `npm run verify:router` re-runs it | Live on Windows, results in docs/VERIFICATION_REPORT.md |
| Universal Router (THE-VEL's own, not in Claude Code) | Settings → Universal Router: a ranked list of models for each role (Brain runs the session, Executor and Coding run subagents, Assistant runs read-only ones). A credit, quota or rate-limit error moves the run to the next model at once, with the whole conversation. "Simulate limit reached" tests it mid-task. Also a scan for desktop AI apps and a DuckDuckGo search panel | Live: Gemini drained mid-task, Groq finished it. Browser |
| Tools | Read, Write, Edit, NotebookEdit, Glob, Grep, Bash (with background shells), BashOutput, KillShell, WebFetch, WebSearch, TodoWrite, Skill, Task, AskUser, ExitPlanMode, Memory, Browser, Computer | Live, except AskUser and ExitPlanMode (automated) |
| Permission modes | A menu like Claude Code's: Auto (decides itself, still asks before destructive commands), Manual (asks before changes), Accept edits, Plan, and Bypass permissions behind an Enable button with a confirmation. Keys 1–4 pick one. Plus allow and deny rules | Automated and browser |
| Plan and Build | The agent pill has two choices. Plan researches without changing anything, replies with an implementation plan and asks you to switch to Build; Build builds it | Automated |
| Slash commands | /help, /clear, /compact, /loop, /model, /agents, /permissions, /mcp, /memory, /todos, /cost, /resume, /plan, /init, /doctor, /revert all answer in the app. /clear starts the model fresh while keeping the transcript | Automated |
| Context meter | The size of the last request as the provider counted it; before that, an estimate including the system prompt and tools. Compaction is saved, so a reload keeps the summary and the messages it kept | Automated |
| Workspace trust | A folder's own hooks, MCP servers, providers, mode and rules stay off until approved, and approval resets if they change | Live |
| Terminal panel | Several real PTY shells in the workspace (Ctrl+\`), with credentials removed from their environment | Live |
| Browser panel | A shared headless Chromium that you and the agent both use. Select an element, or draw on the page with the pencil, rectangle and text tools and send the marked-up screenshot to the prompt. The agent's Browser tool can read the page as a list of elements with refs, find, fill, hover, wait and read the console | Live: tool actions against real Chromium |
| CLI | `thevel` (interactive), `-p`, `--output-format`, `--continue`, `--resume`, `--worktree`, `--effort`, `--system-prompt`, `--append-system-prompt`, `--allowedTools`, `--disallowedTools`, `bg`, `trust`, `mcp`, `plugin` | Live |
| Scheduled tasks | Settings → Schedules: `every 30m`, `daily 09:00` or a cron line, each run a new session, only while the app is open | Browser, with a test-only stand-in model |
| `/loop` | Repeats a prompt on an interval while the session stays open | Automated: the command only, not a real repeat |
| Background tasks | `thevel bg "<task>"`, with `list`, `logs` and `stop`. In the app, sessions keep running when you switch away | Live |
| Worktrees | In the CLI (`--worktree`) and the app (under New Session) | Live and browser |
| Output styles | Default, Concise, Explanatory, Learning, plus your own in `~/.harness/output-styles/` | Live |
| Auto-memory | Notes the agent keeps per project, outside the repository, with an off switch | Live |
| Status line | `statusLine` in user settings runs your command; shown in the app and the terminal | Automated |
| Keyboard shortcuts | Rebind in Settings → Appearance (the app, not the terminal), including `Ctrl+B` and `Ctrl+Enter` | Browser |
| Sessions | Resume, fork, checkpoints and revert, compaction, memory files | Live and automated |
| Task animations | Ring for thinking, feather quill for writing, and others for reading, search, terminal, web, subagents and waiting | Live |

## Providers

No single app can include every provider in the world, since new ones appear all the time.
THE-VEL has native adapters, a directory, and an "Any other service" form that works with
anything speaking the OpenAI chat format, which most providers do.

| Provider | Status |
|---|---|
| Gemini (native) | Tested live: key, model list, chat, tool rounds, full project build |
| OpenAI-format adapter | Tested live by pointing it at Google's compatible endpoint: model list and a tool call, then a fix for its second step, covered by automated tests |
| OpenRouter | Key and 420-model list tested live. Chat could not be tested: the account's 50 free requests per day were used up |
| Anthropic, OpenAI, Z.ai, Ollama | Automated tests against each wire format only. No keys, or no local Ollama model, were available |
| The directory (50+ services) | Each hosted address was checked to answer, with no key, by `npm run check:directory`. **None has had a real conversation**: that needs each service's key. Address-specific clouds and local apps were not checked at all |

## Desktop control

The `Computer` tool (screenshot, click, double click, right click, drag, type, keys, scroll,
windows, focus) works on Windows through native libraries. It is off by default and asks
permission in every mode, including Bypass; no hook can approve it. Clicks are refused before
a first screenshot and outside the last one, so a model's wrong guess can't hit whatever is
behind the window it was shown.

Tested on a real desktop against a test window, including Tamil, Japanese and emoji typing,
and stopping part way. A real Gemini model also read that window from a screenshot, typed into
its text box and clicked its button. The approval prompt itself has automated tests. It uses
the main screen only, and wasn't tested with several monitors
or a mixed display scale. Security software on another PC could still block the libraries,
and THE-VEL reports that rather than working around it.

**A model's aim depends on the model.** A cheap vision model can read the screen and type into
the right box but still miss a small button, so check what it did.

## Not built yet

These are separate products or need a hosted backend, and are out of scope for now.

- **Cloud sessions and Remote Control:** these need a hosted service.
- **IDE extensions and a Chrome extension** for your real browser.

## Plugin eval limits

`thevel plugin eval` reads the documented case layout (`evals/**/case.yaml`, or
`prompt.md` plus `graders/*.md`) and scores `regex`, `tool_used`, `tool_order`,
`file_exists` and `llm` graders, each run in a fresh `thevel -p` child with a
temporary workspace, plus JSON and HTML reports and a threshold exit code.

It refuses what it cannot score honestly instead of guessing:

- `baseline` graders (they compare against a recorded file) are reported as a
  load error for that case.
- `context.history_file` is refused; the case runs without a prior transcript.
- MCP calls and mocks are not available, so a grader that needs them will see
  the real tool list instead.
- `scaffold_script` runs only with `--scaffold`; otherwise the case starts in an
  empty workspace.
- The `llm` judge is opt-in (three votes) and costs tokens; the reports and the
  ablation only claim what was actually run. In the baseline arm, only graders
  marked `arm: with-only` are left unscored.

## LSP limits

- The tool supports diagnostics, hover, definition, references and workspace
  symbols. Rename, code actions, formatting and signature help are not built.
- Positions are 1-based in tool input and output; the wire protocol is 0-based
  as usual.
- Server configuration is read once, when the session starts; a settings change
  applies to the next session.
- A project's `.lsp.json`/`lsp.json`/`lspServers` starts processes, so it is only
  read in a folder you trusted, and the trust dialog lists the servers it would
  start.

## Known limits

- **Not proven identical.** Claude Code's system prompt and internals aren't published, so
  matching behaviour here means matching its documentation, not its code.
- **Differences from Claude Code's documented behaviour:**
  - `Ctrl+B` and `Ctrl+Enter` are in the app only. The terminal (`thevel`) reads whole lines, so
    it can't see them; lines typed during a run there wait for it to end.
  - `Ctrl+B` also shows or hides the sessions, as it did before, whenever no command is running.
    Either can be rebound in Settings. It moves commands only, as subagents can't move to the
    background: `Ctrl+Enter` during a subagent interrupts the run instead.
  - There's no `Ctrl+X Ctrl+S`, as `Ctrl+X` is cut in the app. Output of a background command is
    read with `BashOutput`, not from a file.
  - `!` shell mode has no `respondToBashCommands` setting (the agent always responds), history
    completion or file completion.
  - In a `-p` or `bg` run, the time limit applies after the result, while the run stays open for its
    background commands: 10 minutes each by default, for commands started in the background too.
    Claude Code also enforces it during the run and tells the model.
  - There's no separate PowerShell tool: PowerShell is only what Bash runs in without Git Bash. It
    always uses `-ExecutionPolicy Bypass` for its own process, which Group Policy still overrides.
- **Stopping a command** takes about two seconds on Windows, as it reads Git Bash's process table
  first. Programs a command leaves behind with `&` or `nohup` aren't tracked as background
  processes, so they aren't listed or stopped.
- **Universal Router and desktop apps:** THE-VEL doesn't drive desktop apps' chat windows or
  model pickers (through their debug port or otherwise): that would use personal subscriptions
  as an unofficial API, which the apps' terms forbid, and break with every update. Instead it
  is an MCP server the apps can call (`packages/server/src/mcp-bridge.ts`): an app pulls
  subagent tasks when you ask it to, with the model and thinking level you picked in the app.
  Coding CLIs with a documented non-interactive mode (Claude Code's `-p`, Codex's `exec`,
  Gemini CLI's `-p` and others in `packages/server/src/agents.ts`) are found by the scan and
  run subagent tasks with their own logins; each is used only if its `--help` lists the flags
  THE-VEL passes. Fine for your own machine; a product offered to others shouldn't run on their
  claude.ai logins without Anthropic's approval.
  The main session itself always runs on an API model, as it needs a live stream. A desktop
  app can't be switched to another of its models from outside, so sub-models inside an app
  are API models. Scores are yours, or published SWE-bench Verified and GPQA Diamond numbers
  that "Find scores" shows with their source before you use them; none are built in.
- **Models that won't use tools:** if a model claims it did work but called no tool, it's told
  to do the work; if it still doesn't, the app says plainly that nothing changed.
- **Scheduled tasks** only run while THE-VEL is open. One that came due while it was closed runs
  once on the next start. A run that needs approval waits for you.
- **Non-interactive runs** (`-p`, `bg`) have nobody to ask, so anything that would prompt is
  refused unless you allow it with `--permission-mode` or `--allowedTools`.
- **Workspace trust** does not cover skills, commands, agents and `AGENTS.md`, because they
  are text the model reads and every tool they lead to still asks permission. A hostile
  repository could still try to talk the model into something, so read prompts carefully.
- **Hook and MCP changes** apply to new sessions. A session already open keeps the hooks
  you approved even if the file later changes; new sessions will not use them until re-approved.
- **Free tiers:** per-minute limits are retried automatically. Daily limits are reported,
  since waiting would not help.
- **Anthropic refusals:** a refused request stops with a visible error. The API's optional
  server-side `fallbacks` parameter is not enabled.
- **`--effort`** only changes models that support it: Anthropic's, and OpenAI-format models
  marked as reasoning models. Gemini ignores it for now.
- **Platforms:** developed and tested on Windows. CI is set up for Linux too, but has not run yet.
