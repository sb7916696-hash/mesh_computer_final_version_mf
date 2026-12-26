/**
 * Interactive terminal session: real providers, streamed replies, slash commands,
 * and prompts for permissions, questions and plan approval. Sessions are saved,
 * so `thevel --continue` or `--resume <id>` picks one back up.
 */
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { createInterface } from "node:readline";
import { stdin, stdout } from "node:process";
import { MessageSchema, type CanonicalMessage } from "@harness-studio/shared";
import { AgentLoop } from "./loop/agent-loop.js";
import { orderCompactedHistory } from "./context/compaction.js";
import { QuestionEngine, PlanApprovalEngine } from "./loop/questions.js";
import type { HarnessRuntimeEvent } from "./loop/runtime-events.js";
import { cliAuthContext, defaultProviderName, resolveCliModel, resolveCliProvider, TerminalSpinner } from "./cli-runtime.js";
import { CommandRouter, commandRoots } from "./commands/index.js";
import { HookRunner, loadHookConfigs } from "./hooks/runner.js";
import { McpManager, parseMcpServers } from "./mcp/index.js";
import { runStatusLine, statusLineCommand } from "./status-line.js";
import { PermissionEngine } from "./permissions/engine.js";
import { loadPermissionRules } from "./permissions/load.js";
import type { PermissionMode } from "./permissions/modes.js";
import { WorkspaceTrustStore, permissionRuleSources } from "./permissions/workspace-trust.js";
import { enabledPluginComponents } from "./plugins/plugins.js";
import { assembleSystemPrompt, initAgentsMd } from "./prompts/assembly.js";
import { SessionStore, defaultDbPath } from "./sessions/sqlite-store.js";
import { scanSkillCatalog, skillRoots } from "./skills/skills.js";
import { loadAgents } from "./subagents/registry.js";
import { shutdownBackgroundShells } from "./tools/background-shells.js";
import { createComputerTool } from "./tools/computer.js";
import { createBuiltinTools } from "./tools/index.js";

export interface ReplOptions {
  cwd: string;
  maxTurns: number;
  provider: string;
  model?: string;
  mode: PermissionMode;
  allow: string[];
  deny: string[];
  /** a session id, or "latest" for --continue */
  resume?: string;
  effort?: string;
}

/** Saved history, skipping what compaction already summarized. */
export function loadSessionHistory(store: SessionStore, sessionId: string): CanonicalMessage[] {
  return orderCompactedHistory(readSessionHistory(store, sessionId));
}

function readSessionHistory(store: SessionStore, sessionId: string): CanonicalMessage[] {
  const row = store.getSession(sessionId);
  if (row === undefined) throw new Error("Unknown session: " + sessionId);
  const after = row.history_compacted_up_to > 0 ? row.history_compacted_up_to - 1 : 0;
  const out: CanonicalMessage[] = [];
  for (const message of store.listMessagesAfter(sessionId, after)) {
    let blocks: unknown = [];
    try {
      blocks = JSON.parse(message.blocks_json);
    } catch {
      continue;
    }
    const parsed = MessageSchema.safeParse({ id: message.id, role: message.role, blocks });
    if (parsed.success) out.push(parsed.data);
  }
  return out;
}

export function latestSessionId(store: SessionStore, cwd: string): string | null {
  const rows = store.listSessions(path.resolve(cwd)).sort((a, b) => b.updated_at - a.updated_at);
  return rows[0]?.id ?? null;
}

export async function startRepl(opts: ReplOptions): Promise<void> {
  const { cwd } = opts;
  const home = os.homedir();
  const auth = cliAuthContext();
  const trust = new WorkspaceTrustStore(home);
  const trusted = trust.isAllowed(cwd);
  const plugins = enabledPluginComponents(home);

  let providerName = opts.provider !== "" ? opts.provider : await defaultProviderName(auth);
  let provider = resolveCliProvider(providerName, cwd);
  let model = await resolveCliModel(provider, auth, opts.model);

  const skills = scanSkillCatalog([...plugins.skillRoots, ...skillRoots(cwd, home)]);
  const agents = loadAgents(cwd, home, plugins.agentDirs);
  const router = new CommandRouter({ roots: [...plugins.commandRoots, ...commandRoots(cwd, home)] });
  router.setSkills(skills.bodies.values());

  // Lines are queued so typed-ahead or piped input is never lost between prompts.
  const rl = createInterface({ input: stdin });
  const lines: string[] = [];
  const waiting: Array<(line: string | null) => void> = [];
  let closed = false;
  rl.on("line", (line) => {
    const next = waiting.shift();
    if (next !== undefined) next(line);
    else lines.push(line);
  });
  rl.on("close", () => {
    closed = true;
    for (const next of waiting.splice(0)) next(null);
  });
  const ask = (prompt: string): Promise<string | null> => {
    stdout.write(prompt);
    const queued = lines.shift();
    if (queued !== undefined) return Promise.resolve(queued);
    if (closed) return Promise.resolve(null);
    return new Promise((resolve) => waiting.push(resolve));
  };

  const spinner = new TerminalSpinner();
  let mode: PermissionMode = opts.mode;

  const onEvent = (e: HarnessRuntimeEvent): void => {
    if (e.type === "message.delta") {
      spinner.stop();
      stdout.write(e.text);
      return;
    }
    if (e.type === "permission.requested") {
      spinner.stop();
      void (async () => {
        const answer = await ask(
          "\nAllow " + e.request.toolName + "? " + JSON.stringify(e.request.input).slice(0, 300) + "\n  [y]es  [s]ession  [p]roject  [n]o > ",
        );
        const a = (answer ?? "n").trim().toLowerCase();
        engine.resolve({
          requestId: e.request.requestId,
          decision: a === "y" || a === "yes" ? "allow_once" : a === "s" ? "allow_session" : a === "p" ? "allow_project" : "deny",
        });
      })();
      return;
    }
    if (e.type === "question.requested") {
      spinner.stop();
      void (async () => {
        const answer = await ask(
          "\n" + e.question.question + "\n" + e.question.options.map((o, i) => "  " + (i + 1) + ". " + o).join("\n") + "\n> ",
        );
        const picked = e.question.options[Number(answer) - 1];
        questions.resolve(e.questionId, picked !== undefined ? { selections: [picked] } : { selections: [], freeText: answer ?? "" });
      })();
      return;
    }
    if (e.type === "plan.approval_requested") {
      spinner.stop();
      void (async () => {
        const answer = await ask("\n" + e.planMarkdown + "\n\nApprove this plan? [y]es [n]o > ");
        planEngine.resolve(
          e.requestId,
          (answer ?? "").trim().toLowerCase().startsWith("y")
            ? { kind: "approve", proceedMode: "default" }
            : { kind: "reject", feedback: "The user did not approve the plan." },
        );
      })();
      return;
    }
    if (spinner.update(e)) {
      if (e.type === "tool_call.started") stdout.write("\n[" + e.toolName + "]\n");
      return;
    }
    if (e.type === "tool_call.started") stdout.write("\n[" + e.toolName + "]\n");
    else if (e.type === "tool_result.recorded" && e.isError) stdout.write("[" + e.toolName + " failed]\n");
    else if (e.type === "provider.retry") stdout.write("[retrying: " + e.reason + "]\n");
  };

  const questions = new QuestionEngine(onEvent);
  const planEngine = new PlanApprovalEngine(onEvent);
  const engine = new PermissionEngine({
    workspaceRoot: cwd,
    mode,
    sessionId: "repl",
    settingsLocalPath: path.join(cwd, ".harness", "settings.local.json"),
    loadPersistedRules: trusted,
    wrapPersist: (write) => trust.editByUser(cwd, write),
    rules: [
      ...loadPermissionRules(cwd, permissionRuleSources(cwd, home, trusted)),
      ...opts.allow.map((toolPattern) => ({ toolPattern, effect: "allow" as const, source: "session" as const })),
      ...opts.deny.map((toolPattern) => ({ toolPattern, effect: "deny" as const, source: "session" as const })),
    ],
    headlessAutoDeny: false,
  });

  const dbPath = defaultDbPath();
  fs.mkdirSync(path.dirname(dbPath), { recursive: true });
  const store = new SessionStore(dbPath);
  let sessionId = "cli-" + Date.now() + "-" + Math.random().toString(36).slice(2, 8);
  let history: CanonicalMessage[] = [];
  const resumeId = opts.resume === "latest" ? latestSessionId(store, cwd) : opts.resume;
  if (resumeId != null) {
    sessionId = resumeId;
    history = loadSessionHistory(store, sessionId);
    stdout.write("Resumed " + sessionId + " (" + history.length + " messages).\n");
  } else {
    store.createSession({
      id: sessionId,
      workspace: path.resolve(cwd),
      title: "CLI session",
      mode,
      provider_id: providerName,
      model_id: model.id,
    });
  }

  const hooks = new HookRunner({
    configs: [
      ...loadHookConfigs([
        { base: home, file: path.join(".harness", "settings.json"), source: "user" },
        ...(trusted
          ? [
              { base: path.resolve(cwd), file: path.join(".harness", "settings.json"), source: "project" as const },
              { base: path.resolve(cwd), file: path.join(".harness", "settings.local.json"), source: "local" as const },
            ]
          : []),
      ]),
      ...plugins.hooks,
    ],
    sessionId,
    cwd,
  });

  const mcpConfigs: Record<string, import("./mcp/index.js").McpServerConfig> = { ...plugins.mcpServers };
  const userDoc = readDoc(path.join(home, ".harness", "settings.json"));
  for (const doc of [userDoc, trusted ? readDoc(path.join(cwd, ".harness", "settings.json")) : {}]) {
    try {
      Object.assign(mcpConfigs, parseMcpServers(doc.mcpServers));
    } catch (e) {
      stdout.write("[mcp config ignored: " + (e as Error).message + "]\n");
    }
  }
  const mcp = new McpManager(mcpConfigs, {
    getSecret: (keyId) => auth.getSecret(keyId),
    log: (_level, message) => stdout.write("[mcp] " + message + "\n"),
  });
  if (Object.keys(mcpConfigs).length > 0) await mcp.connectAll();

  const buildLoop = (): AgentLoop =>
    new AgentLoop({
      ...(opts.effort !== undefined ? { effort: opts.effort } : {}),
      provider,
      auth,
      model,
      tools: [
        ...createBuiltinTools({ skillBodies: skills.bodies, subagents: { defs: agents.defs, bodies: agents.bodies }, memory: userDoc.autoMemory !== false }),
        ...(userDoc.desktopControl === true ? [createComputerTool()] : []),
        ...mcp.bridgedTools(),
      ],
      systemPrompt: assembleSystemPrompt({ workspaceRoot: cwd, mode, skillBodies: skills.bodies }).systemPrompt,
      workspaceRoot: cwd,
      config: { maxTurns: opts.maxTurns },
      history,
      permissions: engine,
      hooksRunner: hooks,
      store,
      sessionId,
      subagents: { defs: agents.defs, bodies: agents.bodies },
      questions,
      planEngine,
      mode,
      depth: 0,
      onEvent,
    });

  let loop = buildLoop();
  let running = false;
  let loopTimer: ReturnType<typeof setInterval> | null = null;
  let loopPrompt: string | null = null;
  const statusCommand = statusLineCommand();
  if (Object.keys(mcpConfigs).length > 0) router.setMcpPrompts(mcp.promptCommands());
  rl.on("SIGINT", () => {
    if (running) {
      loop.abort();
      stdout.write("\n[stopped]\n");
    } else {
      rl.close();
    }
  });

  const runPrompt = async (text: string): Promise<void> => {
    running = true;
    const res = await loop.run(text);
    running = false;
    spinner.stop();
    history = res.history;
    if (res.error !== undefined && res.stopReason === "error") stdout.write("\n[error] " + res.error + "\n");
    else stdout.write("\n");
    // An aborted loop stays aborted, so continue with a fresh one.
    if (res.stopReason === "cancelled") loop = buildLoop();
  };

  stdout.write(
    "THE-VEL · " + providerName + " · " + model.id + " · " + mode + " · " + path.resolve(cwd) +
      (trusted ? "" : "\nThis folder's hooks, MCP servers and rules are off. Run `thevel trust` after reviewing them.") +
      "\nType /help for commands, /exit to quit.\n",
  );

  while (true) {
    if (statusCommand !== null) {
      const usage = store.sumUsage(sessionId);
      const status = await runStatusLine(statusCommand, {
        session_id: sessionId,
        cwd: path.resolve(cwd),
        model: { id: model.id, provider: providerName },
        usage: { input_tokens: usage.input_tokens, output_tokens: usage.output_tokens },
      });
      if (status !== null) stdout.write("\n" + status);
    }
    const answer = await ask("\n> ");
    if (answer === null) break;
    const line = answer.trim();
    if (line === "") continue;
    if (line === "/exit" || line === "/quit" || line === "exit") break;

    if (line.startsWith("/")) {
      const outcome = await router.execute(line, cwd, {
        loop: (request) => {
          if (request === undefined) return loopPrompt !== null ? "Repeating: " + loopPrompt : "No loop running.";
          if (loopTimer !== null) clearInterval(loopTimer);
          loopTimer = null;
          loopPrompt = null;
          if (request === null) return "Loop stopped.";
          loopPrompt = request.prompt;
          loopTimer = setInterval(() => {
            // Skipped while a turn runs, rather than queueing up behind it.
            if (running || loopPrompt === null) return;
            void runPrompt(loopPrompt).then(() => stdout.write("\n> "));
          }, request.intervalMs);
          loopTimer.unref();
          return "Repeating every " + Math.round(request.intervalMs / 60_000) + " min while this session stays open. Stop with /loop stop.";
        },
        clear: () => {
          history = [];
          store.clearHistoryView(sessionId);
          loop = buildLoop();
          return "Conversation cleared.";
        },
        compact: async (focus) => {
          const r = await loop.compactNow(focus);
          return "Compacted: " + r.beforeTokens + " → " + r.afterTokens + " tokens.";
        },
        model: async (target) => {
          if (target === undefined) return "Current model: " + providerName + "/" + model.id;
          const slash = target.indexOf("/");
          const nextProvider = slash > 0 ? target.slice(0, slash) : providerName;
          const candidate = resolveCliProvider(nextProvider, cwd);
          // OpenRouter ids contain a slash themselves, so keep the rest whole.
          const nextModel = await resolveCliModel(candidate, auth, slash > 0 ? target.slice(slash + 1) || undefined : target);
          providerName = nextProvider;
          provider = candidate;
          model = nextModel;
          loop = buildLoop();
          return "Model set to " + providerName + "/" + model.id;
        },
        agents: () => agents.defs.map((d) => "- " + d.name + (d.description !== "" ? ": " + d.description : "")).join("\n"),
        plan: () => {
          mode = mode === "plan" ? opts.mode : "plan";
          engine.setMode(mode);
          loop = buildLoop();
          return "Mode: " + mode;
        },
        mcp: () =>
          mcp.health().map((h) => h.name + ": " + h.status + " (" + h.tools.length + " tools)").join("\n") || "No MCP servers configured.",
        memory: () => {
          const file = assembleSystemPrompt({ workspaceRoot: cwd, mode, skillBodies: skills.bodies }).memoryPath;
          return file !== undefined ? "Memory file: " + file : "No memory file yet. Create one with /init.";
        },
        cost: () => {
          const u = store.sumUsage(sessionId);
          return "Tokens this session: " + u.input_tokens + " in, " + u.output_tokens + " out.";
        },
        resume: () => "Sessions: " + store.listSessions(path.resolve(cwd)).slice(0, 10).map((s) => s.id).join(", "),
        init: () => {
          const { created, file } = initAgentsMd(cwd);
          return (created ? "Created " : "Already exists: ") + file;
        },
      });
      if (outcome.kind === "builtin") stdout.write(outcome.output + "\n");
      else if (outcome.kind === "prompt") await runPrompt(outcome.prompt);
      else if (outcome.kind === "mcp_prompt") {
        try {
          await runPrompt(await mcp.expandPrompt(outcome.server, outcome.prompt, outcome.args));
        } catch (e) {
          stdout.write((e as Error).message + "\n");
        }
      }
      else stdout.write(outcome.message + "\n");
      continue;
    }

    await runPrompt(line);
  }

  spinner.stop();
  if (loopTimer !== null) clearInterval(loopTimer);
  rl.close();
  try {
    await hooks.fire("SessionEnd", {});
  } catch { /* a broken hook never blocks exit */ }
  await mcp.shutdown();
  await shutdownBackgroundShells();
  store.close();
}

function readDoc(file: string): Record<string, unknown> {
  try {
    const parsed: unknown = JSON.parse(fs.readFileSync(file, "utf-8"));
    return typeof parsed === "object" && parsed !== null ? (parsed as Record<string, unknown>) : {};
  } catch {
    return {};
  }
}
