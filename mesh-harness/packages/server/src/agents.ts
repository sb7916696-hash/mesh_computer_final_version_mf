/**
 * Coding agents THE-VEL can hand work to without an API key.
 *
 * CLI agents (Claude Code, Codex, Gemini CLI and others) have a documented non-interactive
 * mode: given a task, they do it in a folder and print the result. The scan finds each one
 * on PATH and only counts it as ready if its `--help` lists the flags used here, so a
 * version without them is never run with guessed arguments.
 *
 * MCP apps (Claude Desktop, Cursor, Windsurf, VS Code, Antigravity, LM Studio) can't be
 * given a task from outside, but they can call THE-VEL as an MCP server and pull tasks; this
 * is where each keeps its MCP settings, so THE-VEL can add itself to all of them at once.
 */
import { execFile, spawn } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { promisify } from "node:util";
import { killTree } from "@harness-studio/harness";
import { ADAPTER_FOR, localAcpAgents } from "./router/acp-registry.js";
import { looksLike, loadCatalog } from "./router/cli-catalog.js";

const run = promisify(execFile);

/** How much an agent may do, from the THE-VEL session's own mode. */
export type AgentAccess = "read" | "edit" | "full";

export interface CliAgentDef {
  id: string;
  name: string;
  /** Executable names to look for on PATH, best first. */
  commands: string[];
  /** Arguments that print the help for the non-interactive mode. */
  helpArgs: string[];
  /** Each must appear in that help, or the agent isn't used. */
  requires: string[];
  /** The command line for one task. `prompt` is plain text without quotes or shell characters. */
  args(prompt: string, access: AgentAccess, help: string): string[];
  /** How to start it as an ACP server, when it has one: a live session instead of one command. */
  /** How it exposes itself as an MCP server (`codex mcp-server`), from its docs (cli-catalog.json). */
  mcpServer?: string[];
  /** Its catalog entry: where it comes from, for the record. */
  catalog?: { repo: string; install: string | null };
  /** `file`: a different program that serves it over ACP (an installed adapter, from the ACP registry). */
  acp?: { args: string[]; helpArgs: string[]; requires: string[]; file?: string };
  /** Speaks only ACP (an adapter such as claude-code-acp): no one-shot mode. */
  acpOnly?: boolean;
  /** Where its installer puts it when that isn't on PATH, relative to the home folder. */
  homePaths?: string[];
  /** Lists the models its login gives access to, one per line as "id<TAB>label". */
  modelsArgs?: string[];
  /** How to pick a model for one run. */
  modelArgs?: (model: string) => string[];
  /** How to tell it which folder to work in, when it doesn't just use the one it starts in. */
  dirArgs?: (cwd: string) => string[];
}

const has = (help: string, flag: string) => help.includes(flag);

export const CLI_AGENTS: CliAgentDef[] = [
  // ACP adapters for agents that don't speak it themselves. Used only if already installed.
  {
    id: "claude-code-acp",
    name: "Claude Code (ACP)",
    commands: ["claude-code-acp"],
    helpArgs: ["--version"],
    requires: [],
    args: () => [],
    acp: { args: [], helpArgs: ["--version"], requires: [] },
    acpOnly: true,
  },
  {
    id: "codex-acp",
    name: "Codex (ACP)",
    commands: ["codex-acp"],
    helpArgs: ["--version"],
    requires: [],
    args: () => [],
    acp: { args: [], helpArgs: ["--version"], requires: [] },
    acpOnly: true,
  },
  {
    id: "claude-code",
    name: "Claude Code",
    commands: ["claude"],
    helpArgs: ["--help"],
    requires: ["--print", "--permission-mode"],
    modelArgs: (model) => ["--model", model],
    args: (prompt, access) => ["-p", prompt, "--output-format", "text", "--permission-mode", access === "full" ? "bypassPermissions" : access === "read" ? "plan" : "acceptEdits"],
  },
  {
    id: "codex",
    name: "Codex CLI",
    commands: ["codex"],
    helpArgs: ["exec", "--help"],
    requires: ["--skip-git-repo-check", "--sandbox"],
    modelArgs: (model) => ["-m", model],
    args: (prompt, access) => ["exec", "--skip-git-repo-check", "--sandbox", access === "read" ? "read-only" : "workspace-write", prompt],
  },
  {
    id: "gemini-cli",
    name: "Gemini CLI",
    commands: ["gemini"],
    helpArgs: ["--help"],
    requires: ["--prompt"],
    acp: { args: ["--experimental-acp"], helpArgs: ["--help"], requires: ["--experimental-acp"] },
    args: (prompt, access, help) => [
      "-p", prompt,
      ...(has(help, "--approval-mode") ? ["--approval-mode", access === "full" ? "yolo" : access === "read" ? "default" : "auto_edit"] : access !== "read" && has(help, "--yolo") ? ["--yolo"] : []),
    ],
  },
  {
    id: "qwen-code",
    name: "Qwen Code",
    commands: ["qwen"],
    helpArgs: ["--help"],
    requires: ["--prompt"],
    acp: { args: ["--experimental-acp"], helpArgs: ["--help"], requires: ["--experimental-acp"] },
    args: (prompt, access, help) => [
      "-p", prompt,
      ...(has(help, "--approval-mode") ? ["--approval-mode", access === "full" ? "yolo" : access === "read" ? "default" : "auto_edit"] : access !== "read" && has(help, "--yolo") ? ["--yolo"] : []),
    ],
  },
  {
    id: "cursor-agent",
    name: "Cursor Agent",
    commands: ["cursor-agent"],
    helpArgs: ["--help"],
    requires: ["--print"],
    args: (prompt, access, help) => ["-p", prompt, ...(has(help, "--output-format") ? ["--output-format", "text"] : []), ...(access !== "read" && has(help, "--force") ? ["--force"] : [])],
  },
  {
    id: "copilot-cli",
    name: "GitHub Copilot CLI",
    commands: ["copilot"],
    helpArgs: ["--help"],
    requires: ["--prompt"],
    args: (prompt, access, help) => ["-p", prompt, ...(access !== "read" && has(help, "--allow-all-tools") ? ["--allow-all-tools"] : [])],
  },
  {
    id: "aider",
    name: "Aider",
    commands: ["aider"],
    helpArgs: ["--help"],
    requires: ["--message", "--yes-always"],
    args: (prompt, access, help) => ["--message", prompt, "--yes-always", ...(has(help, "--no-auto-commits") ? ["--no-auto-commits"] : []), ...(access === "read" && has(help, "--dry-run") ? ["--dry-run"] : [])],
  },
  {
    id: "opencode",
    name: "OpenCode",
    commands: ["opencode"],
    helpArgs: ["run", "--help"],
    requires: ["--dir"],
    modelArgs: (model) => ["-m", model],
    // `opencode run` picks its own project folder otherwise, and can't find the task file.
    dirArgs: (cwd) => ["--dir", cwd],
    acp: { args: ["acp"], helpArgs: ["acp", "--help"], requires: ["ACP"] },
    args: (prompt, access, help) => ["run", ...(access !== "read" && has(help, "--auto") ? ["--auto"] : []), prompt],
  },
  {
    id: "goose",
    name: "Goose",
    commands: ["goose"],
    helpArgs: ["run", "--help"],
    requires: ["--text"],
    acp: { args: ["acp"], helpArgs: ["acp", "--help"], requires: ["ACP"] },
    args: (prompt) => ["run", "--text", prompt],
  },
  {
    id: "amp",
    name: "Amp",
    commands: ["amp"],
    helpArgs: ["--help"],
    requires: ["--execute"],
    args: (prompt, access, help) => ["--execute", prompt, ...(access === "full" && has(help, "--dangerously-allow-all") ? ["--dangerously-allow-all"] : [])],
  },
  {
    id: "droid",
    name: "Factory Droid",
    commands: ["droid"],
    helpArgs: ["exec", "--help"],
    requires: ["--auto"],
    args: (prompt, access) => ["exec", "--auto", access === "full" ? "high" : access === "read" ? "low" : "medium", prompt],
  },
  {
    // Antigravity's command-line agent. Its installer puts it in ~/.gemini/bin, not on PATH.
    id: "antigravity-cli",
    name: "Antigravity CLI (agy)",
    commands: ["agy"],
    homePaths: [".gemini/bin/agy.exe", ".gemini/bin/agy"],
    helpArgs: ["--help"],
    requires: ["--print", "--model", "--mode"],
    modelsArgs: ["models"],
    modelArgs: (model) => ["--model", model],
    args: (prompt, access) => ["-p", prompt, "--output-format", "text", "--mode", access === "read" ? "plan" : access === "full" ? "auto" : "accept-edits", ...(access === "full" ? ["--dangerously-skip-permissions"] : [])],
    // `agy acp --help`: "Start the Agent Client Protocol (ACP) stdio server". One live session per
    // chat instead of a fresh agy per step (router/acp-brain.ts).
    acp: { args: ["acp"], helpArgs: ["acp", "--help"], requires: ["Agent Client Protocol"] },
  },
  {
    // Freebuff 0.2.36 is interactive only: its --help lists login, doctor, --continue and --cwd,
    // and no one-shot mode. It is listed so the scan says so; it becomes usable as soon as a
    // version's help shows a print mode.
    id: "freebuff",
    name: "Freebuff",
    commands: ["freebuff"],
    helpArgs: ["--help"],
    requires: ["--print"],
    args: (prompt) => ["--print", prompt],
  },
  {
    id: "crush",
    name: "Crush",
    commands: ["crush"],
    helpArgs: ["run", "--help"],
    requires: ["run"],
    args: (prompt) => ["run", prompt],
  },
];

export interface FoundCliAgent {
  id: string;
  name: string;
  path: string;
  /** Found in its install folder rather than on PATH. */
  offPath?: boolean;
  /** It can run as a live ACP session. */
  acp: boolean;
  /** Its help text lists the flags THE-VEL needs. */
  ready: boolean;
  /** Why not, when it isn't. */
  problem?: string;
}

/**
 * Every program on PATH, read once (per PATH value) instead of one `where.exe` per name: THE-VEL now
 * looks up ~170 names (its catalog and the ACP registry), and a process each took most of a minute.
 * Same order as Windows: the first PATH folder that has the name wins, and in a folder, PATHEXT's
 * order (.COM, .EXE, .BAT, .CMD); a name with no executable extension is skipped on Windows.
 */
let pathIndex: { key: string; map: Map<string, string> } | null = null;
function indexPath(): Map<string, string> {
  const pathVar = process.env.PATH ?? process.env.Path ?? "";
  if (pathIndex?.key === pathVar) return pathIndex.map;
  const win = process.platform === "win32";
  const exts = win ? (process.env.PATHEXT ?? ".COM;.EXE;.BAT;.CMD").toLowerCase().split(";").filter(Boolean) : [];
  const map = new Map<string, string>();
  for (const dir of pathVar.split(path.delimiter).filter(Boolean)) {
    let entries: string[];
    try {
      entries = fs.readdirSync(dir);
    } catch {
      continue;
    }
    const best = new Map<string, { file: string; rank: number }>();
    for (const entry of entries) {
      let name = entry;
      let rank = 0;
      if (win) {
        const ext = path.extname(entry).toLowerCase();
        rank = exts.indexOf(ext);
        if (rank < 0) continue;
        name = entry.slice(0, -ext.length).toLowerCase();
      }
      const prev = best.get(name);
      if (prev === undefined || rank < prev.rank) best.set(name, { file: path.join(dir, entry), rank });
    }
    for (const [name, b] of best) if (!map.has(name)) map.set(name, b.file);
  }
  pathIndex = { key: pathVar, map };
  return map;
}

async function which(command: string): Promise<string | null> {
  if (!/[\\/.]/.test(command)) {
    const hit = indexPath().get(process.platform === "win32" ? command.toLowerCase() : command);
    return hit ?? null;
  }
  try {
    const { stdout } = await run(process.platform === "win32" ? "where.exe" : "which", [command], { encoding: "utf-8", timeout: 5_000, windowsHide: true });
    const lines = stdout.split(/\r?\n/).map((l) => l.trim()).filter(Boolean);
    // On Windows npm puts a POSIX script and a .cmd side by side: the .cmd is the one to run.
    return lines.find((l) => /\.(exe|cmd|bat)$/i.test(l)) ?? lines[0] ?? null;
  } catch {
    return null;
  }
}

const isShim = (file: string) => /\.(cmd|bat)$/i.test(file);

/** Quotes one argument for cmd.exe. Arguments with shell characters are refused before this. */
const quote = (arg: string) => (/[\s"]/.test(arg) ? '"' + arg.replace(/"/g, '\\"') + '"' : arg);

/**
 * An agent's help text, read once per program version: kept on disk keyed by the file, its size
 * and its modified time, so THE-VEL's start doesn't run every agent's --help again (that took 38 s
 * for ten agents, one after another, on 2026-11-09). An updated agent changes its file, so its help
 * is read again.
 */
const HELP_CACHE_FILE = path.join(os.homedir(), ".harness", "agent-help-cache.json");
let helpDisk: Record<string, string> | null = null;

function helpKey(file: string, args: string[]): string | null {
  try {
    const st = fs.statSync(file);
    return [file, st.size, Math.round(st.mtimeMs), args.join(" ")].join("|");
  } catch {
    return null;
  }
}

async function helpOf(file: string, args: string[]): Promise<string> {
  const key = process.env.VITEST === undefined ? helpKey(file, args) : null;
  if (key !== null) {
    helpDisk ??= (() => {
      try {
        return JSON.parse(fs.readFileSync(HELP_CACHE_FILE, "utf8")) as Record<string, string>;
      } catch {
        return {};
      }
    })();
    const cached = helpDisk[key];
    if (cached !== undefined) return cached;
  }
  let text: string;
  try {
    const { stdout, stderr } = isShim(file)
      ? await run(quote(file) + " " + args.map(quote).join(" "), { encoding: "utf-8", timeout: 15_000, windowsHide: true, shell: process.env.ComSpec ?? "cmd.exe" } as never)
      : await run(file, args, { encoding: "utf-8", timeout: 15_000, windowsHide: true });
    text = String(stdout) + String(stderr);
  } catch (e) {
    const err = e as { stdout?: string; stderr?: string };
    text = String(err.stdout ?? "") + String(err.stderr ?? "");
  }
  if (key !== null && helpDisk !== null && text.trim() !== "") {
    helpDisk[key] = text.slice(0, 60_000);
    try {
      fs.mkdirSync(path.dirname(HELP_CACHE_FILE), { recursive: true });
      fs.writeFileSync(HELP_CACHE_FILE, JSON.stringify(helpDisk));
    } catch { /* a cache */ }
  }
  return text;
}

const helpCache = new Map<string, string>();

/** The agent's file in its usual install folder, when it isn't on PATH. */
export function homeFile(def: CliAgentDef, home = os.homedir()): string | null {
  for (const rel of def.homePaths ?? []) {
    const full = path.join(home, ...rel.split("/"));
    const windowsExe = /.(exe|cmd)$/i.test(full);
    if ((process.platform === "win32") === windowsExe && fs.existsSync(full)) return full;
  }
  return null;
}

/**
 * What an npm `.cmd` wrapper really starts: `node <its script>` or the program it points at. Run
 * that way there is no cmd in between, so a prompt with quotes or newlines can go on the command
 * line as it is. Null when the file isn't such a wrapper.
 */
export function unwrapShim(file: string): { command: string; prefix: string[] } | null {
  if (!/\.(cmd|bat)$/i.test(file)) return null;
  let text: string;
  try {
    text = fs.readFileSync(file, "utf8");
  } catch {
    return null;
  }
  // The program it starts is the last path in it; an earlier `IF EXIST "%dp0%\node.exe"` is
  // only its check for a node next to it.
  const target = [...text.matchAll(/"%~?dp0%?\\([^"%]+?\.(js|mjs|cjs|exe))"/gi)].filter((m) => !/^node\.exe$/i.test(m[1]!)).at(-1);
  if (target === undefined) return null;
  const resolved = path.join(path.dirname(file), target[1]!);
  if (!fs.existsSync(resolved)) return null;
  if (target[2]!.toLowerCase() === "exe") return { command: resolved, prefix: [] };
  const localNode = path.join(path.dirname(file), "node.exe");
  return { command: fs.existsSync(localNode) ? localNode : process.execPath, prefix: [resolved] };
}

/** Where to run an agent from: PATH first, then its install folder. */
export async function agentFile(def: CliAgentDef): Promise<string | null> {
  for (const command of def.commands) {
    const file = await which(command);
    if (file !== null) return file;
  }
  return homeFile(def);
}

/** Names that suggest an AI coding agent. Local model runtimes (ollama, lmstudio) are left out: they aren't agents. */
// Names of coding-agent programs, from the ACP registry and the CLI docs researched on 2026-11-09.
const AGENT_NAMES = /^(?:claude|codex|gemini|opencode|qwen|kimi|kimchi|kilo|kilocode|cline|roo|aider|goose|amp|droid|crush|cursor-agent|copilot|codebuff|freebuff|plandex|openhands|devin|warp|kiro|trae|continue|cn|grok|deepseek|mistral|vibe|auggie|augment|junie|letta|forge|qoder|qodercli|codebuddy|iflow|bob|dimcode|dirac|harn|stakpak|vtcode|poolside|pool|crow|autohand|minion|nova|fast-agent|deepagents|sigit|cortex|mercury|octomind|raven|raxol|zen|agent|ai)(?:[-_]?(?:cli|code|agent|ai|acp))?$/i;

/** What a CLI's --help says it can do, for an agent the table doesn't know yet. */
export function defFromHelp(command: string, help: string): CliAgentDef | null {
  const has = (re: RegExp) => re.test(help);
  // Every ACP form the agents in the ACP registry and their docs use (researched 2026-11-09):
  // `--acp` (Gemini, Copilot, Qwen, Cline, Auggie), `acp` (OpenCode, goose, Kiro, Kimi, Cursor),
  // `--experimental-acp` (older Gemini), `--acp=true` (Junie), `--mode acp` (Kimchi),
  // `serve acp` (Harn), `agent stdio` (Grok), `exec --output-format acp-daemon` (Droid).
  const acpArgs = has(/--experimental-acp\b/) ? ["--experimental-acp"]
    : has(/(?:^|\s)--acp\b/) ? ["--acp"]
    : has(/^\s+acp\b/m) ? ["acp"]
    : has(/--mode\b[^\n]*\bacp\b/) ? ["--mode", "acp"]
    : has(/acp-daemon/) ? ["exec", "--output-format", "acp-daemon"]
    : has(/^\s+agent\b[^\n]*\bstdio\b/m) ? ["agent", "stdio"]
    : null;
  // Every one-shot form: `-p/--print` (Claude Code, Gemini, Qwen, Copilot, Cursor, agy, Kimi),
  // `--prompt`, `exec` (Codex, Droid), `run` (OpenCode, goose, Crush), `--message` (Aider),
  // `-x/--execute` (Amp), `chat --no-interactive` (Kiro).
  const once = has(/(?:^|[\s,])--print\b/) ? (p: string) => ["--print", p]
    : has(/(?:^|[\s,])--prompt\b/) ? (p: string) => ["--prompt", p]
    : has(/^\s+exec\b/m) ? (p: string) => ["exec", p]
    : has(/^\s+run\b/m) ? (p: string) => ["run", p]
    : has(/(?:^|[\s,])--message\b/) ? (p: string) => ["--message", p]
    : has(/(?:^|[\s,])--execute\b/) ? (p: string) => ["--execute", p]
    : has(/--no-interactive\b/) && has(/^\s+chat\b/m) ? (p: string) => ["chat", "--no-interactive", p]
    : null;
  if (acpArgs === null && once === null) return null;
  const model = has(/(?:^|[\s,])--model\b/) ? (m: string) => ["--model", m] : has(/(?:^|\s)-m[,\s]/) ? (m: string) => ["-m", m] : undefined;
  return {
    id: "auto-" + command.toLowerCase().replace(/[^a-z0-9]+/g, "-"),
    name: command + " (found by its --help)",
    commands: [command],
    helpArgs: ["--help"],
    requires: [],
    args: once ?? (() => []),
    ...(acpArgs !== null ? { acp: { args: acpArgs, helpArgs: ["--help"], requires: [] } } : {}),
    ...(once === null ? { acpOnly: true } : {}),
    ...(model !== undefined ? { modelArgs: model } : {}),
  };
}

let autoDone: Promise<void> | null = null;
/**
 * Adds every agent-like program on PATH that the table doesn't know, from its own --help, so
 * a machine with any number of CLI agents works without code changes. Runs once per process.
 */
export function discoverUnknownAgents(pathVar = process.env.PATH ?? process.env.Path ?? ""): Promise<void> {
  autoDone ??= (async () => {
    const known = new Set(CLI_AGENTS.flatMap((d) => d.commands.map((c) => c.toLowerCase())));
    const names = new Set<string>();
    for (const dir of pathVar.split(path.delimiter).filter(Boolean)) {
      let entries: string[] = [];
      try {
        entries = fs.readdirSync(dir);
      } catch {
        continue;
      }
      for (const entry of entries) {
        const ext = path.extname(entry).toLowerCase();
        if (process.platform === "win32" && ext !== ".exe" && ext !== ".cmd") continue;
        const base = process.platform === "win32" ? entry.slice(0, -ext.length) : entry;
        if (AGENT_NAMES.test(base) && !known.has(base.toLowerCase())) names.add(base);
      }
    }
    const defs = await Promise.all([...names].slice(0, 30).map(async (name) => {
      const file = await which(name);
      return file === null ? null : defFromHelp(name, await helpOf(file, ["--help"]));
    }));
    for (const def of defs) if (def !== null && !CLI_AGENTS.some((d) => d.id === def.id)) CLI_AGENTS.push(def);
    await addCatalogAgents();
    await addRegistryAgents();
  })();
  return autoDone;
}

/**
 * Every agent in the official ACP registry that is installed here gets its ACP command from the
 * registry: a known agent without one gets it (or its installed adapter's), an unknown one is
 * added, with whatever one-shot ways its own --help shows. Nothing is downloaded.
 */
/**
 * Every agent in THE-VEL's catalog (123 agents, cli-catalog.json) whose binary is installed: added
 * with the connection templates its own README documents, merged with what its --help shows. A
 * known agent gets the catalog's MCP-server command and repo. The help must look like that agent.
 */
async function addCatalogAgents(): Promise<void> {
  if (process.env.VITEST !== undefined) return;
  for (const c of loadCatalog()) {
    if (c.binary === null) continue;
    const known = CLI_AGENTS.find((d) => d.commands.some((x) => x.toLowerCase() === c.binary!.toLowerCase()));
    if (known !== undefined) {
      if (c.mcpServer !== undefined && known.mcpServer === undefined) known.mcpServer = c.mcpServer;
      known.catalog ??= { repo: c.repo, install: c.install };
      continue;
    }
    const file = await which(c.binary);
    if (file === null) continue;
    const help = await helpOf(file, ["--help"]);
    if (!looksLike(c, help)) continue;
    const fromHelp = defFromHelp(c.binary, help);
    const oneshot = c.oneshot;
    CLI_AGENTS.push({
      id: "cat-" + c.id,
      name: c.name,
      commands: [c.binary],
      helpArgs: ["--help"],
      requires: [],
      // Its --help first; else the one-shot form its README documents.
      args: fromHelp !== null && fromHelp.acpOnly !== true ? fromHelp.args : oneshot !== undefined ? (prompt: string) => oneshot.map((a) => (a === "{prompt}" ? prompt : a)) : () => [],
      ...(fromHelp?.modelArgs !== undefined ? { modelArgs: fromHelp.modelArgs } : {}),
      ...(c.acp !== undefined ? { acp: { args: c.acp, helpArgs: [], requires: [] } } : fromHelp?.acp !== undefined ? { acp: fromHelp.acp } : {}),
      ...(c.mcpServer !== undefined ? { mcpServer: c.mcpServer } : {}),
      ...((fromHelp === null || fromHelp.acpOnly === true) && oneshot === undefined ? { acpOnly: true } : {}),
      catalog: { repo: c.repo, install: c.install },
    });
  }
}

async function addRegistryAgents(): Promise<void> {
  // Tests don't look at what happens to be installed on the machine running them.
  if (process.env.VITEST !== undefined) return;
  let local: Awaited<ReturnType<typeof localAcpAgents>> = [];
  try {
    local = await localAcpAgents(which);
  } catch {
    return;
  }
  for (const a of local) {
    const targetId = ADAPTER_FOR[a.registryId];
    const known = CLI_AGENTS.find((d) => (targetId !== undefined ? d.id === targetId : d.commands.some((c) => c.toLowerCase() === a.command.toLowerCase())));
    const acp = { args: a.args, helpArgs: [], requires: [], file: a.file };
    if (known !== undefined) {
      if (known.acp === undefined) known.acp = acp;
      continue;
    }
    if (targetId !== undefined) continue; // an adapter for an agent that isn't installed
    const help = await helpOf(a.file, ["--help"]);
    const fromHelp = defFromHelp(a.command, help);
    CLI_AGENTS.push({
      id: "acp-" + a.registryId,
      name: a.name,
      commands: [a.command],
      helpArgs: ["--help"],
      requires: [],
      args: fromHelp?.args ?? (() => []),
      ...(fromHelp?.modelArgs !== undefined ? { modelArgs: fromHelp.modelArgs } : {}),
      acp,
      ...(fromHelp === null || fromHelp.acpOnly === true ? { acpOnly: true } : {}),
    });
  }
}

export async function findCliAgents(): Promise<FoundCliAgent[]> {
  await discoverUnknownAgents();
  // Every agent at once: one slow --help no longer holds up the others.
  const results = await Promise.all(CLI_AGENTS.map(async (def): Promise<FoundCliAgent | null> => {
    let file: string | null = null;
    for (const command of def.commands) {
      file = await which(command);
      if (file !== null) break;
    }
    const offPath = file === null ? homeFile(def) : null;
    file ??= offPath;
    if (file === null) return null;
    const help = await helpOf(file, def.helpArgs);
    helpCache.set(def.id, help);
    // An ACP command from the registry needs no help check (its requires are empty).
    const acpHelp = def.acp === undefined || def.acp.requires.length === 0 ? "" : def.acp.helpArgs.join(" ") === def.helpArgs.join(" ") ? help : await helpOf(file, def.acp.helpArgs);
    const acp = def.acp !== undefined && def.acp.requires.every((flag) => acpHelp.includes(flag));
    const missing = def.acpOnly === true ? [] : def.requires.filter((flag) => !help.includes(flag));
    const ready = def.acpOnly === true ? acp : missing.length === 0;
    return { id: def.id, name: def.name, path: file, acp, ready: ready || acp, ...(offPath !== null ? { offPath: true } : {}), ...(!ready && !acp ? { problem: "This version's help doesn't list " + missing.join(", ") } : {}) };
  }));
  return results.filter((r): r is FoundCliAgent => r !== null);
}

/** How to start an agent as an ACP server. */
export async function acpCommand(agentId: string): Promise<{ file: string; args: string[]; shell: boolean }> {
  const def = CLI_AGENTS.find((d) => d.id === agentId);
  if (def?.acp === undefined) throw new Error(agentId + " has no ACP mode");
  const file = def.acp.file ?? (await agentFile(def));
  if (file !== null) return { file, args: def.acp.args, shell: isShim(file) };
  throw new Error(def.name + " isn't installed or isn't on PATH.");
}

/** The user's environment, as an agent they installed gets in their terminal; THE-VEL's and npm's own settings left out. */
export function agentEnv(agentId?: string, cwd?: string): NodeJS.ProcessEnv {
  // On Windows a TERM inherited from Git Bash ("xterm-256color") makes agents that check it expect
  // a Unix terminal: Aider stopped with "Found xterm-256color, while expecting a Windows console".
  // A hidden terminal (pty-agent.ts) sets its own TERM.
  const env = Object.fromEntries(Object.entries(process.env).filter(([name]) => !/^(?:HARNESS_|npm_)/i.test(name) && !(process.platform === "win32" && /^(?:TERM|COLORTERM|TERM_PROGRAM)$/i.test(name))));
  // No agent THE-VEL runs may open the user's browser: Aider, told to answer yes to everything,
  // accepted its own "Login to OpenRouter?" offer and opened openrouter.ai on every connection
  // test. BROWSER is the standard setting (Python's webbrowser, xdg-open, many CLIs); it is set
  // to a command that succeeds and does nothing, so no real browser is tried after it.
  env.BROWSER = process.platform === "win32" ? "C:/Windows/System32/cmd.exe /d /c rem" : "true";
  const lean = agentId === undefined ? null : leanConfig(agentId, cwd ?? process.cwd());
  return lean === null ? env : { ...env, ...lean };
}

/** The MCP servers an OpenCode config file lists, read leniently (it may have comments). */
function opencodeMcpNames(file: string): string[] {
  try {
    const text = fs.readFileSync(file, "utf-8").replace(/^\s*\/\/.*$/gm, "").replace(/\/\*[\s\S]*?\*\//g, "");
    const doc = JSON.parse(text) as { mcp?: Record<string, unknown> };
    return Object.keys(doc.mcp ?? {});
  } catch {
    return [];
  }
}

/**
 * Settings for one routed run only, through the environment, so the user's own files stay as
 * they are. OpenCode: every MCP server it would load is switched off (OPENCODE_CONFIG_CONTENT,
 * which takes precedence over the config files). With the user's MCP servers on, OpenCode sends
 * 128+ tool definitions with every request, which some models reject outright, costs tokens on
 * every call, and makes starting a session take a minute.
 */
export function leanConfig(agentId: string, cwd: string): Record<string, string> | null {
  if (agentId !== "opencode") return null;
  const files = [
    path.join(home(), ".config", "opencode", "opencode.json"),
    path.join(home(), ".config", "opencode", "opencode.jsonc"),
    path.join(cwd, "opencode.json"),
    path.join(cwd, "opencode.jsonc"),
    path.join(cwd, ".opencode", "opencode.json"),
    path.join(cwd, ".opencode", "opencode.jsonc"),
  ];
  const names = [...new Set(files.flatMap(opencodeMcpNames))];
  if (names.length === 0) return null;
  return { OPENCODE_CONFIG_CONTENT: JSON.stringify({ mcp: Object.fromEntries(names.map((n) => [n, { enabled: false }])) }) };
}

const LIMIT_TEXT = /usage limit|rate limit|quota|out of credits|credit balance|exceeded your|too many requests|\b429\b|limit reached/i;

export interface CliRunResult {
  output: string;
  limitReached: boolean;
  exitCode: number | null;
}

/**
 * Runs one task with a CLI agent in `cwd`. The task text goes in a file the agent is told
 * to read, so nothing from it ever passes through a shell.
 */
export async function runCliAgent(agentId: string, task: string, cwd: string, access: AgentAccess, signal: AbortSignal, model?: string): Promise<CliRunResult> {
  const def = CLI_AGENTS.find((d) => d.id === agentId);
  if (def === undefined) throw new Error("Unknown agent: " + agentId);
  const file = await agentFile(def);
  if (file === null) throw new Error(def.name + " isn't installed or isn't on PATH.");
  const help = helpCache.get(def.id) ?? (await helpOf(file, def.helpArgs));
  helpCache.set(def.id, help);

  const dir = path.join(cwd, ".harness", "tasks");
  fs.mkdirSync(dir, { recursive: true });
  const taskFile = path.join(dir, "task-" + Date.now().toString(36) + ".md");
  fs.writeFileSync(taskFile, task, "utf-8");
  const relative = path.relative(cwd, taskFile).replace(/\\/g, "/");
  const prompt = "Do the task described in the file " + relative + " in this folder. Read that file first. When done, reply with what you did and what you found";
  const args = [...def.args(prompt, access, help), ...(model !== undefined && def.modelArgs !== undefined ? def.modelArgs(model) : [])];
  if (args.some((a) => /["%&|<>^]/.test(a))) throw new Error("Refusing to pass shell characters to " + def.name);

  // An agent the user installed runs with their environment, as it would in their terminal:
  // its own login may live there.
  const env = agentEnv();
  const child = isShim(file)
    ? spawn(quote(file) + " " + args.map(quote).join(" "), { cwd, env, shell: process.env.ComSpec ?? "cmd.exe", windowsHide: true })
    : spawn(file, args, { cwd, env, windowsHide: true });
  child.stdin?.end();
  let out = "";
  const append = (chunk: Buffer): void => {
    out += chunk.toString("utf-8");
    if (out.length > 400_000) out = out.slice(-400_000);
  };
  child.stdout?.on("data", append);
  child.stderr?.on("data", append);
  const kill = (): void => {
    if (child.pid !== undefined) void killTree(child.pid);
  };
  signal.addEventListener("abort", kill, { once: true });
  const timer = setTimeout(kill, 45 * 60_000);
  try {
    const exitCode = await new Promise<number | null>((resolve) => {
      child.on("error", (e) => {
        out += "\n" + e.message;
        resolve(-1);
      });
      child.on("close", (code) => resolve(code));
    });
    const text = out.trim();
    return { output: text, exitCode, limitReached: exitCode !== 0 && LIMIT_TEXT.test(text.slice(-4000)) };
  } finally {
    clearTimeout(timer);
    signal.removeEventListener("abort", kill);
    fs.rmSync(taskFile, { force: true });
  }
}

/* ------------------------------ MCP apps ------------------------------ */

export interface McpAppDef {
  id: string;
  name: string;
  /** Where its MCP settings live. */
  file: () => string;
  /** The key that holds the servers. */
  key: "mcpServers" | "servers";
  /** VS Code wants a type on each entry. */
  typed?: boolean;
  /** Installed, when the settings folder alone doesn't say (it may not exist yet). */
  present?: () => boolean;
}

const home = () => os.homedir();
const appData = () => process.env.APPDATA ?? path.join(home(), "AppData", "Roaming");

export const MCP_APPS: McpAppDef[] = [
  { id: "claude", name: "Claude Desktop", file: () => process.platform === "darwin" ? path.join(home(), "Library", "Application Support", "Claude", "claude_desktop_config.json") : path.join(appData(), "Claude", "claude_desktop_config.json"), key: "mcpServers" },
  { id: "cursor", name: "Cursor", file: () => path.join(home(), ".cursor", "mcp.json"), key: "mcpServers" },
  { id: "windsurf", name: "Windsurf", file: () => path.join(home(), ".codeium", "windsurf", "mcp_config.json"), key: "mcpServers" },
  { id: "vscode", name: "Visual Studio Code", file: () => process.platform === "darwin" ? path.join(home(), "Library", "Application Support", "Code", "User", "mcp.json") : path.join(appData(), "Code", "User", "mcp.json"), key: "servers", typed: true },
  { id: "antigravity", name: "Antigravity IDE", file: () => path.join(home(), ".gemini", "antigravity", "mcp_config.json"), key: "mcpServers" },
  { id: "lmstudio", name: "LM Studio", file: () => path.join(home(), ".lmstudio", "mcp.json"), key: "mcpServers" },
  { id: "gemini-cli", name: "Gemini CLI", file: () => path.join(home(), ".gemini", "settings.json"), key: "mcpServers" },
  // Codebuff's docs: `.agents/mcp.json`, looked up in the project, its parent, then the home folder.
  { id: "freebuff", name: "Freebuff", file: () => path.join(home(), ".agents", "mcp.json"), key: "mcpServers", present: () => onPath("freebuff") },
];

/** True when a command is on PATH (where.exe / which), checked without running it. */
function onPath(command: string): boolean {
  const exts = process.platform === "win32" ? (process.env.PATHEXT ?? ".EXE;.CMD").split(";") : [""];
  return (process.env.PATH ?? process.env.Path ?? "").split(path.delimiter).some((dir) => dir !== "" && exts.some((ext) => fs.existsSync(path.join(dir, command + ext.toLowerCase())) || fs.existsSync(path.join(dir, command + ext))));
}

/** Whether the app seems installed: its settings folder exists. */
export function mcpAppPresent(app: McpAppDef): boolean {
  if (app.present !== undefined) return app.present();
  return fs.existsSync(path.dirname(app.file()));
}

export function mcpAppConnected(app: McpAppDef): boolean {
  try {
    const doc = JSON.parse(fs.readFileSync(app.file(), "utf-8")) as Record<string, Record<string, unknown> | undefined>;
    return doc[app.key]?.["the-vel"] !== undefined;
  } catch {
    return false;
  }
}

/** Adds THE-VEL to one app's MCP settings, keeping a copy of the file as it was. */
export function connectMcpApp(app: McpAppDef, entry: { command: string; args: string[] }): string {
  const file = app.file();
  let doc: Record<string, unknown> = {};
  if (fs.existsSync(file)) {
    const text = fs.readFileSync(file, "utf-8");
    try {
      doc = text.trim() === "" ? {} : (JSON.parse(text) as Record<string, unknown>);
    } catch {
      throw new Error(app.name + "'s settings aren't plain JSON, so THE-VEL won't change them: " + file);
    }
    fs.copyFileSync(file, file + ".before-the-vel.bak");
  }
  const servers = typeof doc[app.key] === "object" && doc[app.key] !== null ? (doc[app.key] as Record<string, unknown>) : {};
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, JSON.stringify({ ...doc, [app.key]: { ...servers, "the-vel": app.typed === true ? { type: "stdio", ...entry } : entry } }, null, 2) + "\n", "utf-8");
  return file;
}
