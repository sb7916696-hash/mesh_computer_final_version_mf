# Changelog

## 0.1.0

First version of THE-VEL.

### Changed

- **THE-VEL is the head; models only say what to do.** The router now picks a *model* for each
  prompt, and THE-VEL runs every tool itself. Models it can call directly (OpenCode Zen, OpenRouter,
  Groq, Gemini, local Ollama / LM Studio) come first: free and local ones, paid ones only if allowed.
  Sign-in-only CLI models (agy, Codex, Claude Code) join as plain thinkers in read-only mode:
  they write `<tool_call>` commands and THE-VEL runs them and sends back the results. A CLI agent
  doing the whole task with its own tools is now only the last resort. A model keeps the prompt for
  all its steps; if it fails before saying anything (limit, busy, dropped connection) it rests and the
  next model takes the same step with the whole conversation and tool history.
- **THE-VEL connects every CLI agent by itself.** No agent is hand-wired: from each one's own
  `--help` THE-VEL works out how to use it as a model (prompt flag, read-only mode, forced JSON
  reply), tries those ways once with a small task, keeps the one that works for that version and
  shows it in the Router panel. New, updated or newly signed-in agents are tried again.
- **Agents are ready before the first prompt.** At startup THE-VEL finds every CLI agent, lists
  its models and starts a session for each agent that speaks ACP (OpenCode's takes over a minute
  here); a prompt sent meanwhile waits and says what is still being prepared. A used ACP session
  is replaced at once by a fresh one.
- **Any CLI agent, not just known ones:** an agent-like program on PATH that THE-VEL has no entry
  for is read from its own `--help` and added with its one-shot and ACP flags.
- **Fairer routing:** a passed test counts less (3, was 8) and an agent not yet used gets a turn;
  each attempt is cut off after 8 minutes, or 4 silent ones; a reply that is only a raw tool call,
  or an agent refusing itself a tool, counts as a failure and goes to the next model.
- **A new router, written from scratch: query → router → a model on this device.** The old role
  router is deleted, not switched off: `role-router.ts`, the model guard, the orchestration modes
  (Best-of-N, Debate, Cascade, Fan-Out), the hand-off envelope, the old calibration suite, desktop
  delegation and the Brain. The new one lives in `packages/server/src/router/`:
  - `rate.ts` rates each prompt easy, medium or hard;
  - `router.ts` ranks every usable model on every CLI agent for that level, spreads the work over
    the agents (each recent pick of an agent costs it a little), puts an agent with daily time
    left first, and on a limit rests that model and hands the task to the next;
  - `transports.ts` reaches each agent its best way, falling through when one fails to start:
    ACP (live, streaming, chosen model), then headless print mode, then MCP worker.
- **The Universal Router is now a CLI router, with no roles.** Brain, Executor, Coding,
  Assistant and Reviewer are gone, and so are orchestration modes and desktop apps. A session on
  "Universal Router · Auto" rates each prompt easy, medium or hard and hands it to the CLI agent
  model that fits best (tier, benchmark priors, test results), which does the work in the folder
  with its own login. A model that hits a limit, is busy or fails rests for a while and the same
  task, with the recent conversation, goes to the next model. Agents and their models are found
  and set up when THE-VEL starts. Settings shows what each level would pick, recent decisions
  and resting models; the top bar shows the last prompt's level and model.

### Added

- **Work folds away:** tool calls, thinking and notices of each step collapse into one line with
  the current task and its animation; click it to see the details.
- **Permission mode menu** like Claude Code's (Auto, Manual, Accept edits, Plan, Bypass
  permissions with Enable), and a new **Auto** mode that runs ordinary work and asks before
  destructive commands. The agent pill is now just **Plan** and **Build**; Plan ends with an
  implementation plan and asks you to switch to Build.
- **Browser drawing tools:** pencil, rectangle and text over the page, sent to the prompt as a
  marked-up screenshot. The agent's Browser tool gained read_page, find, fill, hover, wait and
  console.

### Fixed

- **The system scan missed Freebuff and Antigravity IDE.** It matched a fixed list of names,
  folded Antigravity and Antigravity IDE into one entry, and never read the uninstall registry.
  It now reads the registry, App Paths, resolved Start Menu shortcuts, install and config
  folders, PATH, npm globals and running processes, matches them against
  `app-registry.json`, and lists anything AI-like it doesn't know as a candidate. Every entry
  has a status, a reason code, a fix and its evidence; CLI agents can be tested with one real
  prompt. Antigravity's CLI, `agy`, is found in `~/.gemini/bin` and runs headless.
- A model picked from a provider stayed on the Universal Router. Only "Universal Router" now
  routes; any other model you pick is the one that runs.
- /clear only reset the view: the model still got the whole conversation. It now starts fresh.
- /memory, /todos, /cost, /resume, /plan, /init, /doctor and /revert said "not available" in the
  app. They work now.
- After a reload, compaction lost the messages it had kept. The context meter left out the system
  prompt and tools, showed the pre-compaction size after compacting, and fell back to the
  session's total tokens. The activity line showed the session total instead of this run's.

- **Orchestration modes and calibration** in the Universal Router: Auto, Specialist, Fan-Out,
  Best-of-N with a judge, Cascade, Debate and Pinned; a graded calibration suite per model and
  thinking level; blended scores; a Reviewer role; failover on high demand and dropped connections
  with backoff and recovery.

- **Universal Router** (Settings → Universal Router): each role (Brain, Executor, Coding,
  Assistant) has a ranked list of models. One that runs out of credit or hits a limit hands
  over to the next in the same run, with the whole conversation; a pill in the top bar shows
  who does what. Includes "Simulate limit reached", a scan for desktop AI apps, and DuckDuckGo
  search.
- **Sub-models, thinking levels and project stacks** in the Universal Router: an app moves to
  its next model when one runs out, roles can rebalance by score, each model has a thinking
  level (or auto from the task and stack), and the project's languages and frameworks are
  detected and given to the model.
- **Desktop apps over MCP:** Claude Desktop and Antigravity can take THE-VEL's subagent tasks
  with no API key.

- **One global folder, `~/.harness`,** for settings, providers, MCP servers, skills, agents,
  commands, plugins and sessions, so they're there in every folder. Existing data is copied
  in on first start; the originals stay where they were.
- **Send messages while the agent works,** see every step behind "Working", and stop
  background processes from the same list.
- **Choose or create a folder** in the app. It stays selected after a restart.
- **Commands that run long no longer get killed:** one that reaches its timeout moves to the
  background and keeps going, unless it starts with `sleep`. `Ctrl+B` moves one by hand, and
  `Ctrl+Enter` sends queued messages right away.
- **`/commands` typed during a run** are queued and run when it ends, instead of being refused.
  `/model` applies straight away, from the run's next request.
- **`!command` shell mode:** run a command yourself, and the agent responds to its output.
- **Up arrow** takes back queued messages into the input box.
- **`-p` and `bg` runs** stay open for background commands, for up to 10 minutes each.
- **PowerShell on Windows without Git Bash,** where it was `cmd.exe` before.

- **Add anything from Settings, without editing files:** model providers (a directory of
  more than 50, plus any OpenAI-format service by address), connectors (a directory of
  remote services with sign-in), MCP servers, skills (from a folder, a git address, or
  written in place), plugins and marketplaces, hooks with ready-made starting points,
  and scheduled tasks.
- **Sign-in for remote MCP servers** with OAuth. Tokens stay in the vault.
- **Desktop control** on Windows, through native libraries.
- **Hooks:** `prompt` and `agent` types, and `PermissionRequest`, `PermissionDenied` and
  `PostCompact` events.
- **Scheduled tasks** and `/loop`; **background tasks** with `thevel bg`; **worktree
  sessions** in the app; **output styles**; **a status line**; **custom keyboard
  shortcuts**; **auto-memory**; **plugin options** and `thevel plugin validate`;
  `--effort`; MCP prompts in the terminal; MCP over WebSocket.
- **Workspace trust:** a folder's hooks, MCP servers, providers and rules stay off until
  you approve them, and again after they change.

### Changed

- The app has no mock provider or example models any more. Anthropic's current models are listed
  from the start, and other providers' real models appear when you add a key. Tests keep their
  stand-in in `packages/test-support`, which the app can't reach.
- `thevel` no longer has `--provider mock` or `--script`.

### Fixed

- Gemini's token and cost figures were too high: its running totals were added together.
- A chosen live model could be swapped for a paid one, which caused a 402 error.
- New sessions always used the mock provider.
- Several hook events never fired, and `Edit|Write` matchers never matched.
- Clicking outside what the model was shown is now refused by desktop control.
- A fresh install no longer needs Visual Studio, and `npm start` can run its first build on Windows.
- `-p` runs could stop silently and report success when the model asked a question. They now
  carry on without an answer, and any early stop exits with an error.
- Sign-in status now updates by itself after you finish signing in.
- Help text is easier to read, and form controls have labels for screen readers.
