#!/usr/bin/env node
/**
 * The thevel CLI: runs the agent loop on a task, interactively or headless.
 * Phase 5 adds skills, subagents, MCP servers, and suspension engines.
 */
import path from "node:path";
import fs from "node:fs";
import os from "node:os";
import { fileURLToPath } from "node:url";
import { TerminalSpinner, cliAuthContext, defaultProviderName, ensureWorktree, resolveCliModel, resolveCliProvider } from "./cli-runtime.js";
import { runMcpCommand, runPluginCommand, runWorktreeCommand } from "./cli-manage.js";
import { LOCAL_USAGE, runLocalAutoCommand, runLocalCommand } from "./cli-local.js";
import { runBackgroundCommand, startBackground } from "./background.js";
import { latestSessionId, loadSessionHistory } from "./repl.js";
import { backgroundLimitMs, shutdownBackgroundShells, waitForBackgroundShells } from "./tools/background-shells.js";
import { createComputerTool } from "./tools/computer.js";
import { enabledPluginComponents, pluginComponentsAt } from "./plugins/plugins.js";
import { runEvalCommand } from "./plugins/eval.js";
import { AgentLoop, type TurnResult } from "./loop/agent-loop.js";
import type { HarnessRuntimeEvent } from "./loop/runtime-events.js";
import { QuestionEngine, PlanApprovalEngine } from "./loop/questions.js";
import type { CanonicalMessage } from "@harness-studio/shared";
import { createBuiltinTools } from "./tools/index.js";
import { LspManager } from "./lsp/manager.js";
import { assembleSystemPrompt } from "./prompts/assembly.js";
import { ensureGlobalHome } from "./global-home.js";
import { scanSkillCatalog, skillRoots } from "./skills/skills.js";
import { loadAgents } from "./subagents/registry.js";
import { parseMcpServers, McpManager } from "./mcp/index.js";
import { PermissionEngine } from "./permissions/engine.js";
import { loadPermissionRules } from "./permissions/load.js";
import { WorkspaceTrustStore, permissionRuleSources, type WorkspaceTrustStatus } from "./permissions/workspace-trust.js";
import type { PermissionMode } from "./permissions/modes.js";
import type { Rule } from "./permissions/rules.js";
import { HookRunner, loadHookConfigs } from "./hooks/runner.js";
import { SessionStore, defaultDbPath } from "./sessions/sqlite-store.js";
import { TurnCheckpointer } from "./sessions/checkpoints.js";
import { createSpillStore } from "./context/spill.js";
import { version } from "./meta.js";

interface CliArgs {
  task: string;
  provider: string;
  model?: string;
  cwd: string;
  maxTurns?: number;
  json: boolean;
  jsonDumpSteps: boolean;
  permissionMode: PermissionMode;
  allow: string[];
  deny: string[];
  /** revert <sessionId> <ckptId> */
  revert: { sessionId: string; ckptId: string } | null;
  /** environment self-check */
  doctor: boolean;
  /** trust [--revoke]: approve or withdraw approval of this folder's settings */
  trust: "grant" | "revoke" | null;
  /** -p: print the answer and exit */
  print: boolean;
  outputFormat: "text" | "json" | "stream-json";
  /** session id, or "latest" for --continue */
  resume?: string;
  systemPrompt?: string;
  appendSystemPrompt?: string;
  worktree?: string;
  /** --plugin-dir: an uninstalled plugin loaded for this run only */
  pluginDir?: string;
  effort?: string;
}

function usage(): string {
  return [
    "thevel — THE-VEL CLI (v" + version + ")",
    "",
    "Usage:",
    "  thevel run \"<task>\" [--provider openrouter] [--model <id>]",
    "             [--cwd dir] [--max-turns N] [--json]",
    "             [--permission-mode default|auto|acceptEdits|plan|bypass]",
    "             [--allow Tool(pattern)] [--deny Tool(pattern)]   (repeatable)",
    "  thevel revert <sessionId> <ckptId> [--cwd dir]",
    "  thevel                                interactive session (also: thevel repl)",
    "  thevel -p \"<task>\" [--output-format text|json|stream-json]   print the answer and exit",
    "             [--continue | --resume <id>] [--worktree <name>]",
    "             [--system-prompt <text>] [--append-system-prompt <text>]",
    "             [--allowedTools a,b] [--disallowedTools a,b]",
    "             [--effort low|medium|high|xhigh|max] [--plugin-dir <folder>]",
    "  thevel bg \"<task>\" [flags]             run in the background (also: --bg); bg list | logs <id> | stop <id>",
    "  thevel trust [--revoke] [--cwd dir]   approve this folder's hooks, MCP servers and rules",
    "  thevel mcp list | add <name> <command> [args...] | add --http <name> <url> | remove <name>",
    "  thevel plugin list | browse [text] | install <folder|url|name@marketplace> | remove | enable | disable | validate <folder>",
    "  thevel plugin marketplace list | add <folder|url|owner/repo> | remove <name>",
    "  thevel plugin eval [target] [--model <id>] [--case <glob>] [--tag a,b] [--runs N]",
    "             [--threshold 0..1] [--ablation none|with-without] [--json [file]] [-j N]",
    "  thevel worktree list | create <name> | remove <name> [--force] [--cwd dir]",
    LOCAL_USAGE,
    "  thevel doctor",
    "",
    "Keys come from ANTHROPIC_API_KEY, OPENAI_API_KEY, GEMINI_API_KEY, OPENROUTER_API_KEY",
    "or ZAI_API_KEY, else from the keys saved in Settings → Providers.",
    "Without --provider it uses the first of these with a key.",
    "`harness` still works as an alias for `thevel`.",
  ].join("\n");
}

function parseArgs(argv: string[]): CliArgs {
  const args: CliArgs = {
    task: "", provider: "", cwd: process.cwd(), json: false, jsonDumpSteps: false,
    permissionMode: "default", allow: [], deny: [], revert: null, doctor: false, trust: null,
    print: false, outputFormat: "text",
  };
  const list = (value: string | undefined): string[] => (value ?? "").split(",").map((v) => v.trim()).filter((v) => v !== "");
  if (argv.length === 0) args.task = "__repl__";
  let i = 0;
  while (i < argv.length) {
    const arg = argv[i];
    switch (arg) {
      case "-p":
      case "--print":
        args.print = true;
        args.task = argv[i + 1] ?? "";
        i += 2;
        break;
      case "--output-format": {
        const f = argv[i + 1];
        if (f !== "text" && f !== "json" && f !== "stream-json") throw new Error("--output-format must be text|json|stream-json");
        args.outputFormat = f;
        i += 2;
        break;
      }
      case "--continue":
      case "-c":
        args.resume = "latest";
        i += 1;
        break;
      case "--resume":
      case "-r":
        args.resume = argv[i + 1] ?? "latest";
        i += 2;
        break;
      case "--system-prompt":
        args.systemPrompt = argv[i + 1] ?? "";
        i += 2;
        break;
      case "--append-system-prompt":
        args.appendSystemPrompt = argv[i + 1] ?? "";
        i += 2;
        break;
      case "--worktree":
      case "-w":
        args.worktree = argv[i + 1] ?? "";
        i += 2;
        break;
      case "--plugin-dir":
        args.pluginDir = argv[i + 1] ?? "";
        i += 2;
        break;
      case "--effort": {
        const level = argv[i + 1] ?? "";
        if (!["low", "medium", "high", "xhigh", "max"].includes(level)) throw new Error("--effort must be low|medium|high|xhigh|max");
        args.effort = level;
        i += 2;
        break;
      }
      case "--allowedTools":
      case "--allowed-tools":
        args.allow.push(...list(argv[i + 1]));
        i += 2;
        break;
      case "--disallowedTools":
      case "--disallowed-tools":
        args.deny.push(...list(argv[i + 1]));
        i += 2;
        break;
      case "run":
        args.task = argv[i + 1] ?? "";
        i += 2;
        break;
      case "repl":
        args.task = "__repl__";
        i += 1;
        break;
      case "revert":
        args.revert = { sessionId: argv[i + 1] ?? "", ckptId: argv[i + 2] ?? "" };
        i += 3;
        break;
      case "doctor":
        args.doctor = true;
        i += 1;
        break;
      case "trust":
        args.trust = "grant";
        i += 1;
        break;
      case "--revoke":
        args.trust = "revoke";
        i += 1;
        break;
      case "--provider":
        args.provider = argv[i + 1] ?? "";
        i += 2;
        break;
      case "--model":
        args.model = argv[i + 1];
        i += 2;
        break;
      case "--cwd":
        args.cwd = argv[i + 1] ?? process.cwd();
        i += 2;
        break;
      case "--max-turns":
        args.maxTurns = Number(argv[i + 1]);
        if (!Number.isFinite(args.maxTurns) || args.maxTurns < 1) throw new Error("--max-turns must be a positive integer");
        i += 2;
        break;
      case "--permission-mode": {
        const m = argv[i + 1];
        if (m !== "default" && m !== "auto" && m !== "acceptEdits" && m !== "plan" && m !== "bypass") {
          throw new Error("--permission-mode must be default|auto|acceptEdits|plan|bypass");
        }
        args.permissionMode = m;
        i += 2;
        break;
      }
      case "--allow":
        args.allow.push(argv[i + 1] ?? "");
        i += 2;
        break;
      case "--deny":
        args.deny.push(argv[i + 1] ?? "");
        i += 2;
        break;
      case "--json":
        args.json = true;
        i += 1;
        break;
      case "--json-dump-steps":
        args.jsonDumpSteps = true;
        i += 1;
        break;
      case "--help":
      case "-h":
        process.stdout.write(usage() + "\n");
        process.exit(0);
        break;
      default:
        throw new Error("Unrecognized argument: " + arg);
    }
  }
  if (args.revert !== null) {
    if (args.revert.sessionId === "" || args.revert.ckptId === "") {
      throw new Error("Usage: harness revert <sessionId> <ckptId> [--cwd dir]");
    }
  } else if (!args.doctor && args.trust === null && args.task === "") {
    // Flags without a prompt open an interactive session; `run` and `-p` need one.
    if (argv.includes("run") || args.print) throw new Error("Missing task text; try: thevel run \"fix the failing test\"");
    args.task = "__repl__";
  }
  return args;
}

/** `harness revert <sessionId> <ckptId>`: restore files to a checkpoint (§10.2). */
export async function runRevert(sessionId: string, ckptId: string): Promise<string> {
  const dbPath = defaultDbPath();
  if (!fs.existsSync(dbPath)) return "no session database at " + dbPath;
  const store = new SessionStore(dbPath);
  try {
    const session = store.getSession(sessionId);
    if (!session) return "unknown session " + sessionId;
    const checkpointer = new TurnCheckpointer({
      store,
      sessionId,
      workspaceRoot: session.workspace,
    });
    const r = checkpointer.revertTo(ckptId);
    return [
      "Reverted to checkpoint " + ckptId + " of session " + sessionId,
      "restored: " + (r.restored.join(", ") || "(none)"),
      "deleted: " + (r.deleted.join(", ") || "(none)"),
      "skipped: " + (r.skipped.join(", ") || "(none)"),
    ].join("\n");
  } finally {
    store.close();
  }
}

interface CliSummary {
  status: "success" | "guard" | "cancelled" | "error" | "max_turns";
  stopReason: string;
  turns: number;
  finalText: string;
  toolCalls: Array<{ toolName: string; isError: boolean; chars: number }>;
  usage: { inputTokens: number; outputTokens: number };
  events: HarnessRuntimeEvent[];
}

function summarize(res: TurnResult, events: HarnessRuntimeEvent[]): CliSummary {
  const toolCalls: CliSummary["toolCalls"] = [];
  for (const msg of res.history) {
    if (msg.role !== "assistant") continue;
    for (const b of msg.blocks) if (b.kind === "tool_use") toolCalls.push({ toolName: b.toolName, isError: false, chars: 0 });
  }
  for (const msg of res.history) {
    if (msg.role !== "user") continue;
    for (const b of msg.blocks) {
      if (b.kind !== "tool_result") continue;
      const call = toolCalls.find((c) => !c.isError && c.chars === 0 && b.toolUseId.endsWith(c.toolName));
      if (call) {
        call.chars = b.content.reduce((s, c) => s + (c.kind === "text" ? c.text.length : 0), 0);
        call.isError = b.isError === true;
      }
    }
  }
  const status: CliSummary["status"] =
    res.stopReason === "stop" ? "success"
    : res.stopReason === "loop_guard" ? "guard"
    : res.stopReason === "cancelled" ? "cancelled"
    : res.stopReason === "max_turns" ? "max_turns"
    : "error";
  const finalText = [...res.history].reverse().find((m) => m.role === "assistant")?.blocks.filter((b) => b.kind === "text").map((b) => (b.kind === "text" ? b.text : "")).join("\n") ?? "";
  return {
    status,
    stopReason: res.stopReason,
    turns: res.turns,
    finalText,
    toolCalls,
    usage: res.usage,
    events,
  };
}

/** What a folder's settings would do, shown before anyone approves them. */
function describeTrust(status: WorkspaceTrustStatus): string {
  const lines = ["Folder: " + status.path];
  for (const h of status.hooks) lines.push("  hook   " + h.event + (h.matcher !== null ? " [" + h.matcher + "]" : "") + ": " + h.command);
  for (const s of status.mcpServers) lines.push("  mcp    " + s.name + ": " + s.target);
  for (const p of status.customProviders) lines.push("  model  " + p.displayName + ": " + p.baseUrl);
  if (status.permissionMode !== null) lines.push("  mode   " + status.permissionMode);
  for (const r of status.allowRules) lines.push("  allow  " + r);
  for (const r of status.denyRules) lines.push("  deny   " + r);
  return lines.join("\n");
}

function runTrust(args: CliArgs): void {
  const store = new WorkspaceTrustStore(os.homedir());
  if (args.trust === "revoke") {
    store.revoke(args.cwd);
    process.stdout.write("No longer trusted: " + path.resolve(args.cwd) + "\n");
    return;
  }
  const status = store.status(args.cwd);
  if (status.fingerprint === null || status.state === "not_needed") {
    process.stdout.write("Nothing to trust: this folder has no hooks, MCP servers, providers or rules.\n");
    return;
  }
  process.stdout.write(describeTrust(status) + "\n");
  store.grant(args.cwd, status.fingerprint);
  process.stdout.write("Trusted. Run `thevel trust --revoke` to undo.\n");
}

export async function main(argv: string[]): Promise<void> {
  if (argv[0] === "local" || argv[0] === "local-auto") {
    const out =
      argv[0] === "local-auto"
        ? await runLocalAutoCommand(argv)
        : await runLocalCommand(argv);
    process.stdout.write(out + "\n");
    return;
  }
  if (argv[0] === "mcp" || argv[0] === "plugin" || argv[0] === "plugins") {
    if (argv[0] !== "mcp" && argv[1] === "eval") {
      process.stdout.write((await runEvalCommand(argv.slice(2))) + "\n");
      return;
    }
    process.stdout.write((argv[0] === "mcp" ? runMcpCommand(argv.slice(1)) : runPluginCommand(argv.slice(1))) + "\n");
    return;
  }
  if (argv[0] === "worktree") {
    const rest = argv.slice(1);
    const at = rest.indexOf("--cwd");
    const cwd = at >= 0 ? rest[at + 1] ?? process.cwd() : process.cwd();
    const cleaned = at >= 0 ? rest.filter((_, i) => i !== at && i !== at + 1) : rest;
    process.stdout.write((await runWorktreeCommand(cleaned, cwd)) + "\n");
    return;
  }
  // `thevel bg "<task>" [flags]`, or the same with --bg anywhere in a normal command.
  const bgTask = argv[0] === "bg" && argv[1] !== undefined && !["list", "logs", "stop"].includes(argv[1]) ? argv.slice(1) : argv.includes("--bg") ? argv.filter((a) => a !== "--bg") : null;
  if (bgTask !== null) {
    const parsed = parseArgs(bgTask[0] === "-p" || bgTask[0] === "--print" ? bgTask : ["-p", ...bgTask]);
    // Everything but the task and folder is passed along as given.
    const taskAt = bgTask.indexOf(parsed.task);
    const flags = bgTask.filter((a, i) => i !== taskAt && a !== "-p" && a !== "--print");
    const job = startBackground(parsed.task, flags, path.resolve(parsed.cwd));
    process.stdout.write("Started " + job.id + ". Follow it with: thevel bg logs " + job.id + "\n");
    return;
  }
  if (argv[0] === "bg") {
    process.stdout.write(runBackgroundCommand(argv.slice(1)) + "\n");
    return;
  }
  const args = parseArgs(argv);
  if (args.worktree !== undefined && args.worktree !== "") args.cwd = ensureWorktree(args.cwd, args.worktree);
  if (args.trust !== null) {
    runTrust(args);
    return;
  }
  if (args.doctor) {
    const { runDoctor } = await import("./doctor.js");
    process.exitCode = await runDoctor();
    return;
  }
  if (args.task === "__repl__") {
    const { startRepl } = await import("./repl.js");
    await startRepl({
      cwd: args.cwd,
      maxTurns: args.maxTurns ?? 50,
      provider: args.provider,
      ...(args.model !== undefined ? { model: args.model } : {}),
      mode: args.permissionMode,
      allow: args.allow,
      deny: args.deny,
      ...(args.resume !== undefined ? { resume: args.resume } : {}),
      ...(args.effort !== undefined ? { effort: args.effort } : {}),
    });
    return;
  }
  if (args.revert !== null) {
    process.stdout.write(await runRevert(args.revert.sessionId, args.revert.ckptId) + "\n");
    return;
  }

  /* --- Phase 4 stage wiring (permissions, hooks, session storage) --- */
  const home = os.homedir();
  ensureGlobalHome({ home, installRoot: fileURLToPath(new URL("../../../", import.meta.url)) });
  const trust = new WorkspaceTrustStore(home);
  const trusted = trust.isAllowed(args.cwd);
  if (!trusted) {
    process.stderr.write(
      "[thevel] This folder's hooks, MCP servers and permission rules are off because it is not trusted.\n" +
        "         Review them and turn them on with: thevel trust --cwd \"" + path.resolve(args.cwd) + "\"\n",
    );
  }
  const rules: Rule[] = [...loadPermissionRules(args.cwd, permissionRuleSources(args.cwd, home, trusted))];
  for (const a of args.allow) if (a !== "") rules.push({ toolPattern: a, effect: "allow", source: "session" });
  for (const d of args.deny) if (d !== "") rules.push({ toolPattern: d, effect: "deny", source: "session" });
  const auth = cliAuthContext();
  if (args.provider === "") {
    args.provider = await defaultProviderName(auth);
  }
  const provider = resolveCliProvider(args.provider, args.cwd);
  const model = await resolveCliModel(provider, auth, args.model);

  const dbPath = defaultDbPath();
  let store: SessionStore | undefined;
  let sessionId = "cli-" + Date.now() + "-" + Math.random().toString(36).slice(2, 8);
  let priorHistory: CanonicalMessage[] = [];
  try {
    fs.mkdirSync(path.dirname(dbPath), { recursive: true });
    store = new SessionStore(dbPath);
    const resumeId = args.resume === "latest" ? latestSessionId(store, args.cwd) : args.resume;
    if (resumeId != null) {
      sessionId = resumeId;
      priorHistory = loadSessionHistory(store, sessionId);
    } else {
      store.createSession({
        id: sessionId,
        workspace: path.resolve(args.cwd),
        title: args.task.slice(0, 120),
        mode: args.permissionMode,
        provider_id: args.provider,
        model_id: model.id,
      });
    }
  } catch (e) {
    if (args.resume !== undefined) throw e;
    // storage must never block a run; the session stays memory-only
    process.stderr.write("[harness warn] session storage unavailable: " + (e as Error).message + "\n");
    store = undefined;
    sessionId = "";
  }

  const engine = new PermissionEngine({
    workspaceRoot: args.cwd,
    mode: args.permissionMode,
    sessionId: sessionId || "cli-headless",
    settingsLocalPath: path.join(args.cwd, ".harness", "settings.local.json"),
    loadPersistedRules: trusted,
    wrapPersist: (write) => trust.editByUser(args.cwd, write),
    rules,
    headlessAutoDeny: args.permissionMode !== "bypass",
  });
  const hooksRunner = new HookRunner({
    configs: loadHookConfigs([
      { base: home, file: path.join(".harness", "settings.json"), source: "user" },
      ...(trusted
        ? [
            { base: path.resolve(args.cwd), file: path.join(".harness", "settings.json"), source: "project" as const },
            { base: path.resolve(args.cwd), file: path.join(".harness", "settings.local.json"), source: "local" as const },
          ]
        : []),
    ]),
    sessionId: sessionId || "cli-headless",
    cwd: args.cwd,
  });
  const spill = store !== undefined
    ? createSpillStore(path.join(path.dirname(dbPath), "spill", sessionId))
    : undefined;

  /* --- Phase 5 wiring (skills, subagents, MCP, suspension engines) --- */
  const plugins = enabledPluginComponents(home);
  if (args.pluginDir !== undefined) {
    // --plugin-dir is the eval harness's way to load an uninstalled plugin.
    // Skills, commands and agents only: hooks and MCP servers stay off, as
    // `claude plugin eval` also requires opting in to those.
    const extra = pluginComponentsAt(args.pluginDir, home);
    plugins.skillRoots.push(...extra.skillRoots);
    plugins.commandRoots.push(...extra.commandRoots);
    plugins.agentDirs.push(...extra.agentDirs);
  }
  const skills = scanSkillCatalog([...plugins.skillRoots, ...skillRoots(args.cwd, home)]);
  for (const w of skills.warnings) process.stderr.write("[harness warn] skills: " + w + "\n");
  const agents = loadAgents(args.cwd, home, plugins.agentDirs);
  for (const w of agents.warnings) process.stderr.write("[harness warn] agents: " + w + "\n");

  // MCP servers from .harness/settings.json (project + user); without the S10
  // vault (later phase) secret refs fail to resolve with a clear error.
  const mcpConfigs: Record<string, import("./mcp/index.js").McpServerConfig> = {};
  for (const [base, file] of [
    ["user", path.join(home, ".harness", "settings.json")],
    ...(trusted ? [["project", path.join(args.cwd, ".harness", "settings.json")] as const] : []),
  ] as const) {
    try {
      if (fs.existsSync(file)) {
        Object.assign(mcpConfigs, parseMcpServers(JSON.parse(fs.readFileSync(file, "utf-8"))["mcpServers"]));
      }
    } catch (e) {
      process.stderr.write("[harness warn] mcp config (" + base + ") unread: " + (e as Error).message + "\n");
    }
  }
  const mcpManager = new McpManager(mcpConfigs, {
    getSecret: (keyId) => auth.getSecret(keyId),
    log: (level, msg) => process.stderr.write("[harness " + level + "] " + msg + "\n"),
  });
  if (Object.keys(mcpConfigs).length > 0) await mcpManager.connectAll();

  const assembled = assembleSystemPrompt({ workspaceRoot: args.cwd, mode: args.permissionMode, skillBodies: skills.bodies });
  const systemPrompt = (args.systemPrompt ?? assembled.systemPrompt) +
    (args.appendSystemPrompt !== undefined ? "\n\n" + args.appendSystemPrompt : "");
  const jsonOutput = args.json || (args.print && args.outputFormat === "json");
  const quiet = jsonOutput || args.print;

  const events: HarnessRuntimeEvent[] = [];
  const handleEvent = (e: HarnessRuntimeEvent): void => {
    events.push(e);
    if (args.outputFormat === "stream-json") process.stdout.write(JSON.stringify(e) + "\n");
    else if (!quiet) printEvent(e);
    // headless resolvers get a copy-pasteable hint on the first blocked call
    if (e.type === "permission.requested" && !jsonOutput) {
      process.stderr.write("[harness perm] denied headlessly; allow with: --allow \"" + e.request.suggestedRule + "\"\n");
    }
  };
  // suspension engines share the loop's event stream (AskUser/ExitPlanMode)
  const questions = new QuestionEngine(handleEvent, { headless: true });
  const planEngine = new PlanApprovalEngine(handleEvent, { headless: true });

  const userSettings = (() => {
    try {
      return JSON.parse(fs.readFileSync(path.join(home, ".harness", "settings.json"), "utf-8")) as { desktopControl?: unknown; autoMemory?: unknown };
    } catch {
      return {};
    }
  })();
  const lsp = new LspManager({
    workspaceRoot: args.cwd,
    home,
    allowed: trusted,
    pluginServers: plugins.lspServers,
    log: (message) => process.stderr.write("[harness warn] lsp: " + message + "\n"),
  });
  const tools = [
    ...createBuiltinTools({
      skillBodies: skills.bodies,
      subagents: { defs: agents.defs, bodies: agents.bodies },
      memory: userSettings.autoMemory !== false,
      lsp,
    }),
    ...mcpManager.bridgedTools(),
  ];
  if (userSettings.desktopControl === true) tools.push(createComputerTool());
  const loop = new AgentLoop({
    ...(args.effort !== undefined ? { effort: args.effort } : {}),
    provider,
    auth,
    model,
    tools,
    systemPrompt,
    workspaceRoot: args.cwd,
    history: priorHistory,
    config: args.maxTurns ? { maxTurns: args.maxTurns } : undefined,
    permissions: engine,
    hooksRunner,
    store,
    sessionId: store !== undefined ? sessionId : undefined,
    spill,
    checkpointer: store !== undefined
      ? new TurnCheckpointer({ store, sessionId, workspaceRoot: args.cwd })
      : undefined,
    subagents: { defs: agents.defs, bodies: agents.bodies },
    questions,
    planEngine,
    mode: args.permissionMode,
    depth: 0,
    onEvent: handleEvent,
  });
  const result: TurnResult = await loop.run(args.task);
  spinner.stop();

  // The result comes first: a background command can keep the run open for a while yet.
  const summary = summarize(result, events);
  if (jsonOutput) {
    process.stdout.write(JSON.stringify({ ...summary, sessionId, events: args.jsonDumpSteps ? summary.events : summary.events.map((e) => e.type) }, null, 2) + "\n");
  } else if (args.outputFormat === "stream-json") {
    process.stdout.write(JSON.stringify({ type: "result", status: summary.status, finalText: summary.finalText, sessionId, usage: summary.usage }) + "\n");
  } else if (args.print) {
    process.stdout.write(summary.finalText + "\n");
    if (result.error !== undefined) process.stderr.write(result.error + "\n");
  } else {
    process.stdout.write("\n=== summary ===\n" + JSON.stringify({ ...summary, events: undefined }, null, 2) + "\n");
  }
  if (summary.status !== "success") process.exitCode = 1;

  await waitForBackgroundShells(backgroundLimitMs());
  try {
    await hooksRunner.fire("SessionEnd", {});
  } catch { /* a broken hook never blocks exit */ }
  await shutdownBackgroundShells();
  await mcpManager.shutdown();
  await lsp.shutdown();

  if (store !== undefined) {
    try {
      store.recordUsage(sessionId, {
        provider_id: args.provider,
        model_id: model.id,
        input_tokens: result.usage?.inputTokens ?? 0,
        output_tokens: result.usage?.outputTokens ?? 0,
      });
    } catch { /* trailing write best-effort */ }
    try { store.close(); } catch { /* already closed */ }
  }
}

const spinner = new TerminalSpinner();

function printEvent(e: HarnessRuntimeEvent): void {
  if (spinner.update(e)) return;
  const details = e.type === "tool_result.recorded" ? Object.entries({ isError: e.isError, chars: e.chars }).map(([k, v]) => String(k) + "=" + String(v)).join(" ") : "";
  process.stderr.write("[harness event] " + e.type + (details ? " " + details : "") + "\n");
}

/**
 * True when this module is the process entrypoint.
 *
 * `import.meta.url` is fully resolved, while npm's bin shim on Windows passes
 * a path containing `..\node_modules\.bin\..`. Comparing real paths keeps
 * `harness`, `npx harness`, and `node dist/cli.js` equivalent.
 */
function isEntrypoint(): boolean {
  const arg = process.argv[1];
  if (arg === undefined) return false;
  try {
    return fs.realpathSync(arg) === fs.realpathSync(fileURLToPath(import.meta.url));
  } catch {
    return false;
  }
}

if (isEntrypoint()) {
  let finished = false;
  // Node exits quietly with code 0 if it runs out of work mid-run. That must never read as success.
  process.on("beforeExit", () => {
    if (!finished) {
      process.stderr.write("thevel: the run stopped before it finished.\n");
      process.exitCode = 1;
    }
  });
  main(process.argv.slice(2))
    .catch((err: unknown) => {
      process.stderr.write("harness error: " + (err instanceof Error ? (err.stack ?? err.message) : String(err)) + "\n");
      process.exitCode = 1;
    })
    .finally(() => {
      finished = true;
    });
}
