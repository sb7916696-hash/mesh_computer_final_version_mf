/**
 * THE-VEL connects every CLI agent it finds by itself: nobody tells it how to drive a given agent,
 * and the user is never handed a fix to carry out.
 *
 * The ladder, per agent, stopping at the first step that passes its REAL test:
 *
 *  1. LOCAL-HTTP: the agent's own server, when THE-VEL knows its API (OpenCode's `serve`, whose
 *     OpenAPI document lists per-request tool switches, the model, tokens and structured errors).
 *     Its tools are switched off: the agent is only a brain, and THE-VEL runs every command.
 *  2. CLI-HEADLESS: a one-shot flag its `--help` shows (`-p`, `--print`, `exec`, `run`…), in a
 *     read-only or plan mode the help lists, held to a JSON reply when the help offers that.
 *  3. ACP: recorded when the agent has it, but not used while "Require harness-owned writes" is on,
 *     because over ACP the agent edits files with its own tools.
 *  4. INTERACTIVE-ONLY: none of the above (Freebuff): the missing capability is named, and the agent
 *     can only work as an MCP worker while it is open.
 *
 * Two facts are kept apart (2026-11-07: Codex was called "connected" after one handshake, with no
 * subscription behind it):
 *  - handshakeOk: the protocol works (the server answered its health check, or the agent ran);
 *  - hasUsableQuota: a real model gave a real answer to a real small task in this session.
 * Only both together make an agent "connected", and the proof is made again on every start.
 *
 * An agent whose own settings send it to an API-key provider (Codex → OpenRouter) is labelled by
 * what really answers, and not used: the router does not use API keys (the user's choice).
 */
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import type { HarnessModelRequest } from "@harness-studio/providers";
import { agentEnv, agentFile, CLI_AGENTS, unwrapShim, type CliAgentDef } from "../agents.js";
import { textOf } from "../model-pool.js";
import { classifyUnavailable, describeUnavailable, type Unavailable } from "./availability.js";
import crypto from "node:crypto";
import { acpBrainStream, closeBrain } from "./acp-brain.js";
import { closeMcpAgent, mcpAgentStream } from "./mcp-agent.js";
import { ptyAgentStream } from "./pty-agent.js";
import { cliTextStream, type Way } from "./cli-text.js";
import { openCodeHandshake, openCodeServerStream } from "./opencode-server.js";
import { runHeadless, type Runner } from "./transports.js";

/**
 * Whether an agent reached this way could edit files with its own tools: it has no read-only
 * mode, or in its try it did the work itself. Such a way runs only between a snapshot and a diff,
 * and only for an agent the user has given direct file access.
 */
export function wayMayAct(way: Way & { id?: string; actsItself?: boolean }): boolean {
  if (way.transport === "LOCAL-HTTP") return way.actsItself === true; // its tools are switched off per request
  if (way.transport === "CLI-ACP") return way.actsItself === true; // THE-VEL refuses its edits, deletes and commands
  if (way.transport === "PTY") return true; // in its own terminal it keeps its own tools
  return way.actsItself === true || (way.id ?? "").startsWith("no read-only mode");
}

export interface WayOption extends Way {
  /** The model the proof answered with: null = the agent's own default model. */
  model?: string | null;
  /** In its try it did the work itself as well. */
  actsItself?: boolean;
  /** Short name of the way, e.g. "--mode plan · JSON shape · prompt inline". */
  id: string;
}

/** Raised whenever the ways tried change, so results of an older finder are not kept. */
export const FINDER_VERSION = 9;
/** How long a connection proved with a real answer is trusted across restarts. */
export const KEEP_PROVED_MS = 6 * 60 * 60_000;

/** The honest badge for how an agent is reached. */
export type TransportBadge = "CLI-ACP" | "LOCAL-HTTP" | "CLI-HEADLESS" | "MCP-SERVER" | "PTY" | "MCP-WORKER" | "API-KEY" | "INTERACTIVE-ONLY";

export type ConnectionState = "connected" | "testing" | "quota exhausted" | "rate limited" | "busy" | "not signed in" | "uses an API key" | "no way found" | "interactive only";

export interface Connection {
  agentId: string;
  name: string;
  agentVersion: string;
  state: ConnectionState;
  /** How it is reached (or would be). */
  transport: TransportBadge | null;
  way: WayOption | null;
  /** The protocol works: health check passed, or the agent ran and printed something. */
  handshakeOk: boolean;
  /** A real model gave a real answer to a real task, in this session. */
  hasUsableQuota: boolean;
  /** The model that really answered the proof, as the agent reported it; null when it doesn't say. */
  answeredModel: string | null;
  /** When an allowance or limit is in the way: which, and when it resets. */
  unavailable?: Unavailable;
  note: string;
  /** Every attempt, with the real command (prompt left out) and the real error. */
  tried: Array<{ way: string; transport: TransportBadge; command?: string; ok: boolean; ms: number; error?: string; answeredModel?: string | null }>;
  at: number;
  finder?: number;
}

interface ConnectionsFile {
  version: 1;
  agents: Record<string, Connection>;
}

/** The flags in a help text that keep an agent from changing anything itself. */
const READ_ONLY: Array<{ flag: string; value: string; when: RegExp }> = [
  { flag: "--mode", value: "plan", when: /--mode\b[^\n]*\bplan\b/ },
  { flag: "--permission-mode", value: "plan", when: /--permission-mode\b[\s\S]{0,400}?\bplan\b/ },
  { flag: "--approval-mode", value: "plan", when: /--approval-mode\b[\s\S]{0,400}?\bplan\b/ },
  { flag: "--sandbox", value: "read-only", when: /--sandbox\b[\s\S]{0,400}?read-only/ },
  { flag: "--agent", value: "plan", when: /--agent\b[^\n]*\bplan\b/ },
];

function withoutFlag(args: string[], flag: string): string[] {
  const out: string[] = [];
  for (let i = 0; i < args.length; i++) {
    if (args[i] === flag) {
      i++;
      continue;
    }
    out.push(args[i]!);
  }
  return out;
}

/** The one-shot ways an agent's help allows, best first. Only what the help shows is used. */
export function waysFromHelp(def: CliAgentDef, help: string, shell: boolean): WayOption[] {
  const base = def.args("{prompt}", "read", help);
  if (!base.includes("{prompt}")) return [];
  // Its own read-only mode, if the default line doesn't already have one.
  let readOnly = base;
  let guard = READ_ONLY.find((r) => base.includes(r.flag))?.flag ?? null;
  if (guard === null) {
    const found = READ_ONLY.find((r) => r.when.test(help));
    if (found !== undefined) {
      readOnly = [...base, found.flag, found.value];
      guard = found.flag;
    }
  }
  // A forced reply shape, if the help offers one. Some take the schema's JSON, some a file with
  // it, some either: both are tried (the JSON only where no shell reads the command line).
  let shapedJson: string[] | null = null;
  let shapedFile: string[] | null = null;
  if (/--json-schema\b/.test(help)) {
    const plain = [...withoutFlag(withoutFlag(readOnly, "--output-format"), "--format"), ...(/--output-format\b/.test(help) ? ["--output-format", "json"] : [])];
    shapedJson = [...plain, "--json-schema", "{schemaJson}"];
    shapedFile = [...plain, "--json-schema", "{schema}"];
  } else if (/--output-schema\b/.test(help)) {
    shapedFile = [...readOnly, "--output-schema", "{schema}"];
  }
  const guardName = guard === null ? "no read-only mode" : readOnly.slice(readOnly.indexOf(guard), readOnly.indexOf(guard) + 2).join(" ");
  const ways: WayOption[] = [];
  const add = (args: string[] | null, inline: boolean, shape: "json" | "file" | null) => {
    if (args === null || ((inline || shape === "json") && shell)) return;
    const reply = shape === null ? "<tool_call> text" : shape === "json" ? "JSON shape" : "JSON shape (file)";
    const id = [guardName, reply, inline ? "prompt inline" : "prompt in a file"].join(" · ");
    if (!ways.some((w) => w.id === id)) ways.push({ id, args, inline, structured: shape !== null, transport: "CLI-HEADLESS" });
  };
  add(shapedJson, true, "json");
  add(shapedFile, true, "file");
  add(readOnly, true, null);
  add(shapedFile, false, "file");
  add(readOnly, false, null);
  return ways;
}

/** The small task each way is tried with. */
const PROBE: HarnessModelRequest = {
  model: "probe",
  system: "",
  tools: [{ name: "Write", description: "Write a file", parameters: { type: "object", properties: { file_path: { type: "string" }, content: { type: "string" } }, required: ["file_path", "content"] } as never }],
  messages: [{ id: "probe", role: "user", blocks: [{ kind: "text", text: "Create the file probe.txt containing the word ok." }] }],
};

// agy took 70–200 s for one small step here, so a try gets five minutes.
const TRY_MS = 300_000;

export interface TryResult {
  ok: boolean;
  ms: number;
  error?: string;
  actsItself?: boolean;
  answeredModel?: string | null;
  /** Something came back from the agent at all (its protocol works), even if not an answer. */
  handshake: boolean;
  unavailable?: Unavailable;
}

/**
 * One way, one try, with a real task: did a real model answer with the right command? Whether the
 * agent also did the work itself is checked on disk and recorded.
 */
export async function tryWay(agentId: string, way: Way, run: Runner, opts: { modelId?: string | null; timeoutMs?: number } = {}): Promise<TryResult> {
  const timeoutMs = opts.timeoutMs ?? TRY_MS;
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "thevel-connect-"));
  const started = Date.now();
  const signal = AbortSignal.timeout(timeoutMs);
  let wrote = false;
  let said = "";
  let error: { kind?: string; status?: number; detail: string; retryAfterMs?: number } | undefined;
  let answeredModel: string | null | undefined;
  let modelSource: "reported" | "requested" | undefined;
  let closeProbe: (() => Promise<void>) | null = null;
  let anything = false;
  try {
    const probeKey = "probe-" + crypto.randomUUID();
    const stream = way.transport === "LOCAL-HTTP"
      ? openCodeServerStream(opts.modelId ?? "big-pickle", PROBE, dir, signal, way.structured)
      : way.transport === "CLI-ACP"
        ? acpBrainStream(probeKey, agentId, opts.modelId ?? null, PROBE, dir, signal)
        : way.transport === "MCP-SERVER" && way.file !== undefined
          ? mcpAgentStream(agentId, { file: way.file, args: way.args }, agentEnv(agentId, dir), PROBE, dir, signal)
          : way.transport === "PTY" && way.file !== undefined
            ? ptyAgentStream(agentId, { file: way.file, args: way.args }, agentEnv(agentId, dir), PROBE, dir, signal)
            : cliTextStream(agentId, opts.modelId ?? null, PROBE, dir, signal, run, way);
    closeProbe = way.transport === "CLI-ACP" ? () => closeBrain(probeKey, agentId) : way.transport === "MCP-SERVER" ? () => closeMcpAgent(agentId, dir) : null;
    for await (const e of stream) {
      anything = true;
      if (e.type === "answered-by") {
        answeredModel = e.modelId;
        modelSource = e.modelSource;
      }
      else if (e.type === "tool-call" && /^write$/i.test(e.name) && e.argsDelta.includes("probe.txt")) wrote = true;
      else if (e.type === "text-delta") said += e.text;
      else if (e.type === "error") error = e.error;
    }
  } catch (e) {
    error = { detail: (e as Error).message };
  }
  await closeProbe?.();
  const actedItself = fs.existsSync(path.join(dir, "probe.txt"));
  try {
    fs.rmSync(dir, { recursive: true, force: true, maxRetries: 3, retryDelay: 200 });
  } catch { /* the OS cleans temp */ }
  const ms = Date.now() - started;
  // Only a model the agent reported is called the one that answered; otherwise it's the one asked for.
  const shown = answeredModel === undefined ? undefined : answeredModel === null ? null : modelSource === "reported" ? answeredModel : answeredModel + " (requested; the agent doesn't report which model answered)";
  const base = { ms, ...(shown !== undefined ? { answeredModel: shown } : {}) };
  if (wrote || actedItself) return { ok: true, handshake: true, ...base, ...(actedItself ? { actsItself: true } : {}) };
  // A request too big for a model says nothing about the agent being unavailable.
  const classified = error !== undefined ? (classifyUnavailable(error) ?? undefined) : undefined;
  const unavailable = classified?.state === "CONTEXT_LIMIT" ? undefined : classified;
  if (signal.aborted && !anything) return { ok: false, handshake: false, ...base, error: "No answer within " + Math.round(timeoutMs / 1000) + "s" };
  return { ok: false, handshake: anything, ...base, ...(unavailable !== undefined ? { unavailable } : {}), error: (error?.detail ?? (said.trim() !== "" ? "Answered without a command: " + said.trim().slice(0, 160) : "No answer")).replace(/\s+/g, " ").slice(0, 300) };
}

/** The command line a way runs, with the prompt and schema left out (for the record). */
function commandOf(file: string, way: WayOption): string {
  if (way.transport === "LOCAL-HTTP") return path.basename(file) + " serve  →  POST /session/:id/prompt_async (all tools off)";
  if (way.transport === "CLI-ACP") return path.basename(file) + " acp  →  session/prompt (its edits, deletes and commands refused)";
  if (way.transport === "MCP-SERVER") return path.basename(file) + " " + way.args.join(" ") + "  →  tools/call (prompt tool from its schema, read-only where offered)";
  if (way.transport === "PTY") return path.basename(file) + "  (in a hidden terminal: prompt pasted, screen read)";
  return [path.basename(file), ...way.args.map((a) => (a === "{prompt}" ? "<prompt>" : a === "{schema}" ? "<schema file>" : a === "{schemaJson}" ? "<schema JSON>" : a))].join(" ");
}

/**
 * What really answers behind an agent, read from its own documented settings. Codex's
 * `~/.codex/config.toml` names a `model_provider`; anything but OpenAI's own sign-in is an
 * API-key provider (here: "openrouter", running on OpenRouter's free tier).
 */
export function apiKeyBacking(agentId: string, home = os.homedir()): string | null {
  if (agentId !== "codex") return null;
  try {
    const toml = fs.readFileSync(path.join(home, ".codex", "config.toml"), "utf8");
    const provider = /^\s*model_provider\s*=\s*"([^"]+)"/m.exec(toml)?.[1];
    const model = /^\s*model\s*=\s*"([^"]+)"/m.exec(toml)?.[1];
    if (provider !== undefined && provider !== "openai") return provider + (model !== undefined ? " (model " + model + ")" : "");
  } catch { /* no settings: Codex's default sign-in */ }
  return null;
}

export interface ConnectHooks {
  run?: Runner;
  help?: (def: CliAgentDef, file: string, args: string[]) => Promise<string>;
  locate?: (def: CliAgentDef) => Promise<string | null>;
  now?: () => number;
  /** The model to prove a way with (a free one from the agent's list). */
  probeModel?: (agentId: string) => string | null;
  /** More free models to try when the first one's allowance is used up (per-model limits). */
  probeModels?: (agentId: string) => string[];
  /** OpenCode's server health check (tests replace it). */
  openCodeHandshake?: () => Promise<{ ok: boolean; version: string | null; error?: string }>;
  /** A way was proved with a real answer: the model pool keeps it as that model's test (no second prompt). */
  onProved?: (agentId: string, modelId: string | null, ms: number) => void;
  /** Codex and the like: what really answers behind them (tests replace it). */
  apiKeyBacking?: (agentId: string) => string | null;
}

const connectionStateOf = (u: Unavailable): ConnectionState => (u.state === "QUOTA_EXHAUSTED" || u.state === "BILLING_REQUIRED" ? "quota exhausted" : u.state === "AUTH" || u.state === "CAPABILITY_MISMATCH" ? "not signed in" : "rate limited");

export class Connections {
  private data: ConnectionsFile;
  private readonly running = new Map<string, Promise<Connection>>();
  /** Agents proved with a real answer since this process started: proved once per start, not per call. */
  private readonly provedThisRun = new Set<string>();
  private readonly listeners = new Set<() => void>();

  constructor(private readonly file: string | null, private readonly hooks: ConnectHooks = {}) {
    this.data = { version: 1, agents: {} };
    if (file !== null) {
      try {
        const loaded = JSON.parse(fs.readFileSync(file, "utf8")) as ConnectionsFile;
        if (loaded.version === 1 && typeof loaded.agents === "object") this.data = loaded;
      } catch { /* first run */ }
    }
    // A connection proved with a real answer in the last few hours, by this finder, is kept on a
    // restart: proving every agent again on each start spent a real prompt of each one's
    // allowance every time. If it fails when used, the router moves on and marks it.
    for (const c of Object.values(this.data.agents)) {
      const fresh = c.state === "connected" && c.hasUsableQuota && c.finder === FINDER_VERSION && this.now() - c.at < KEEP_PROVED_MS;
      if (fresh) {
        this.provedThisRun.add(c.agentId);
        continue;
      }
      if (c.state === "testing" || c.state === "connected") c.state = "testing";
      c.hasUsableQuota = false;
    }
  }

  private now(): number {
    return this.hooks.now?.() ?? Date.now();
  }

  private save(): void {
    for (const l of this.listeners) l();
    if (this.file === null) return;
    try {
      fs.mkdirSync(path.dirname(this.file), { recursive: true });
      fs.writeFileSync(this.file, JSON.stringify(this.data, null, 2));
    } catch { /* kept in memory */ }
  }

  onChange(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  /** The way THE-VEL proved for an agent in this session, or null while it has none. */
  wayFor(agentId: string): WayOption | null {
    const c = this.data.agents[agentId];
    return c?.state === "connected" && c.hasUsableQuota ? c.way : null;
  }

  view(): Connection[] {
    return Object.values(this.data.agents).sort((a, b) => a.name.localeCompare(b.name));
  }

  /** Records a connection as found (tests). */
  set(connection: Connection): void {
    this.data.agents[connection.agentId] = connection;
    this.save();
  }

  /** The router saw this agent's allowance run out: no more calls until it resets. */
  markUnavailable(agentId: string, u: Unavailable): void {
    const c = this.data.agents[agentId];
    if (c === undefined) return;
    c.unavailable = u;
    if (u.state === "QUOTA_EXHAUSTED" || u.state === "BILLING_REQUIRED") {
      c.state = "quota exhausted";
      c.hasUsableQuota = false;
    }
    c.note = describeUnavailable(c.name, u);
    this.save();
  }

  /** Connects every agent given, side by side. */
  async connectAll(agents: Array<{ id: string; name: string; ready: boolean; version: string }>, opts: { force?: boolean } = {}): Promise<void> {
    // An agent this scan didn't find (uninstalled, or found by an older rule) is no longer listed.
    const present = new Set(agents.map((a) => a.id));
    for (const id of Object.keys(this.data.agents)) if (!present.has(id)) delete this.data.agents[id];
    this.save();
    await Promise.all(agents.map((a) => this.connect(a, opts).catch(() => undefined)));
  }

  connect(agent: { id: string; name: string; ready: boolean; version: string }, opts: { force?: boolean } = {}): Promise<Connection> {
    const running = this.running.get(agent.id);
    if (running !== undefined) return running;
    const job = this.work(agent, opts).finally(() => this.running.delete(agent.id));
    this.running.set(agent.id, job);
    return job;
  }

  private async work(agent: { id: string; name: string; ready: boolean; version: string }, opts: { force?: boolean }): Promise<Connection> {
    const known = this.data.agents[agent.id];
    if (!opts.force && known?.state === "connected" && known.hasUsableQuota && known.agentVersion === agent.version && this.provedThisRun.has(agent.id)) return known;
    const record = (c: Omit<Connection, "agentId" | "name" | "agentVersion" | "at" | "finder">): Connection => {
      const conn: Connection = { agentId: agent.id, name: agent.name, agentVersion: agent.version, at: this.now(), finder: FINDER_VERSION, ...c };
      this.data.agents[agent.id] = conn;
      this.save();
      return conn;
    };
    // An allowance that is known to be used up is not spent on again before it resets.
    if (!opts.force && known?.unavailable !== undefined && known.unavailable.until > this.now() && known.unavailable.state !== "BUSY") {
      this.data.agents[agent.id] = { ...known, state: connectionStateOf(known.unavailable), hasUsableQuota: false };
      this.save();
      return this.data.agents[agent.id]!;
    }
    const def = CLI_AGENTS.find((d) => d.id === agent.id);
    // No one-shot, ACP or server way: still reachable through a hidden terminal (PTY, last rung).
    const interactiveOnly = def !== undefined && (!agent.ready || def.acpOnly === true) && def.acp === undefined;
    if (def === undefined) {
      return record({ state: "interactive only", transport: "INTERACTIVE-ONLY", way: null, handshakeOk: false, hasUsableQuota: false, answeredModel: null, note: "Its help shows no one-shot prompt flag, no ACP server and no local server, so it can't take a prompt from another program. It can work only as an MCP worker while it is open.", tried: [] });
    }
    const file = await (this.hooks.locate ?? agentFile)(def);
    if (file === null) return record({ state: "no way found", transport: null, way: null, handshakeOk: false, hasUsableQuota: false, answeredModel: null, note: "Not found on this device any more.", tried: [] });
    // What really answers behind it: an API-key provider is not used (the user's choice).
    // What really answers behind it: an agent whose own settings send it to an API-key provider is
    // used (the router takes API-key models again), but labelled by what answers, not by its name.
    const backing = (this.hooks.apiKeyBacking ?? apiKeyBacking)(agent.id);
    const backingNote = backing !== null ? " Its own settings send every prompt to " + backing + ", which runs on an API key: that provider is what answers." : "";
    const readHelp = this.hooks.help ?? ((d: CliAgentDef, f: string, args: string[]) => textOf(f, args, 30_000).catch(() => ""));
    const help = await readHelp(def, file, def.helpArgs);
    const topHelp = def.helpArgs.length > 1 ? await readHelp(def, file, ["--help"]) : help;
    const shell = unwrapShim(file) === null && /\.(cmd|bat)$/i.test(file);
    const ways: WayOption[] = [];
    // Ladder step 1: its own server, when THE-VEL knows that server's API.
    if (agent.id === "opencode" && /^\s+\S*\s*serve\b/m.test(topHelp)) ways.push({ id: "opencode serve · tools off · " + "<tool_call> text", args: [], inline: true, structured: false, transport: "LOCAL-HTTP" });
    // Ladder step 1b: one live ACP session, its own edits and commands refused by THE-VEL. Fastest
    // for multi-step work: started once, keeps the conversation, streams its thinking.
    if (def.acp !== undefined) ways.push({ id: "ACP · live session · own changes refused · <tool_call> text", args: [], inline: true, structured: false, transport: "CLI-ACP" });
    // Ladder step 1c: the agent as an MCP server (`<agent> mcp-server`): from its docs (catalog) or
    // its own --help, never assumed.
    const mcpArgs = def.mcpServer ?? (/^\s+mcp-server\b/m.test(topHelp) ? ["mcp-server"] : null);
    if (mcpArgs !== null) ways.push({ id: "MCP server · " + mcpArgs.join(" ") + " · prompt tool from its schema", args: mcpArgs, inline: true, structured: false, transport: "MCP-SERVER", file });
    // Ladder step 2: one-shot ways from its help (and, for catalog agents, its documented form).
    if (!interactiveOnly) ways.push(...waysFromHelp(def, help, shell));
    // Ladder step 3 (last): a hidden terminal, for an agent with no other way in. The agent keeps
    // its own tools there, so this runs only with direct file access, between a snapshot and a diff.
    ways.push({ id: "hidden terminal (PTY) · its own tools on · <tool_call> text", args: [], inline: true, structured: false, transport: "PTY", file, actsItself: true });
    const acpNote = "";
    if (ways.length === 0) return record({ state: "no way found", transport: null, way: null, handshakeOk: false, hasUsableQuota: false, answeredModel: null, note: "Its help shows no one-shot prompt flag and no server THE-VEL can drive." + acpNote, tried: [] });
    // A way that worked before is proved again first (one call), so "connected" is never stale.
    const previous = !opts.force && known?.way !== null && known?.way !== undefined && known.agentVersion === agent.version && known.finder === FINDER_VERSION ? known.way : null;
    // Ways where the agent can't edit files come first (harness-owned writes): a previous way that
    // can is tried after them, not before, or OpenCode's own server (tools off) is never reached.
    const safe = ways.filter((w) => !wayMayAct(w));
    const order = previous !== null && !wayMayAct(previous)
      ? [previous, ...ways.filter((w) => w.id !== previous.id)]
      : [...safe, ...ways.filter((w) => wayMayAct(w))];
    // Nothing worked before and nothing new is possible: kept, until the agent changes.
    const triedBefore = new Set(known?.tried.map((t) => t.way) ?? []);
    if (!opts.force && known?.state === "no way found" && known.agentVersion === agent.version && known.finder === FINDER_VERSION && ways.every((w) => triedBefore.has(w.id))) return known;
    record({ state: "testing", transport: null, way: null, handshakeOk: false, hasUsableQuota: false, answeredModel: null, note: "Trying " + (order.length === 1 ? "the one way" : order.length + " ways") + " its help allows, with a real small task", tried: [] });
    const tried: Connection["tried"] = [];
    let handshakeOk = false;
    if (agent.id === "opencode" && order.some((w) => w.transport === "LOCAL-HTTP")) {
      const h = await (this.hooks.openCodeHandshake ?? openCodeHandshake)();
      handshakeOk = h.ok;
      if (!h.ok) tried.push({ way: "opencode serve · health check", transport: "LOCAL-HTTP", command: "opencode serve → GET /global/health", ok: false, ms: 0, error: h.error ?? "not healthy" });
    }
    const probeModel = this.hooks.probeModel?.(agent.id) ?? null;
    for (const way of order) {
      if (way.transport === "LOCAL-HTTP" && !handshakeOk) continue;
      let usedModel: string | null = probeModel;
      let result = await tryWay(agent.id, way, this.hooks.run ?? runHeadless, { modelId: probeModel });
      // OpenCode Zen limits each free model on its own: a used-up one hands over to the next free one.
      if (way.transport === "LOCAL-HTTP") {
        for (const next of (this.hooks.probeModels?.(agent.id) ?? []).filter((m) => m !== probeModel).slice(0, 3)) {
          if (result.ok || result.unavailable?.state !== "QUOTA_EXHAUSTED") break;
          tried.push({ way: way.id, transport: "LOCAL-HTTP", command: commandOf(file, way) + " · model " + usedModel, ok: false, ms: result.ms, ...(result.error !== undefined ? { error: result.error } : {}) });
          usedModel = next;
          result = await tryWay(agent.id, way, this.hooks.run ?? runHeadless, { modelId: next });
        }
      }
      // The model asked for was refused or answered nothing usable: the agent's own default model
      // gets one try on the same way (agy, 2026-11-08: "invalid model selection" for a listed model;
      // on 2026-11-07 its default model answered on this very way). Not for a used-up allowance.
      if (!result.ok && probeModel !== null && way.transport !== "LOCAL-HTTP" && (result.unavailable === undefined || result.unavailable.state === "BUSY")) {
        tried.push({ way: way.id, transport: way.transport ?? "CLI-HEADLESS", command: commandOf(file, way) + " --model " + probeModel, ok: false, ms: result.ms, ...(result.error !== undefined ? { error: result.error } : {}) });
        usedModel = null;
        result = await tryWay(agent.id, way, this.hooks.run ?? runHeadless, { modelId: null });
      }
      handshakeOk ||= result.handshake;
      tried.push({ way: way.id, transport: way.transport ?? "CLI-HEADLESS", command: commandOf(file, way), ok: result.ok, ms: result.ms, ...(result.error !== undefined ? { error: result.error } : {}), ...(result.answeredModel !== undefined ? { answeredModel: result.answeredModel } : {}) });
      if (result.ok) {
        this.provedThisRun.add(agent.id);
        try {
          this.hooks.onProved?.(agent.id, usedModel, result.ms);
        } catch { /* the pool's record is a convenience */ }
        const acts = result.actsItself === true;
        return record({
          state: "connected",
          transport: way.transport ?? "CLI-HEADLESS",
          // The model the proof worked with (null: the agent's own default) is the one the router uses first.
          way: { ...way, model: usedModel, ...(acts ? { actsItself: true } : {}) },
          handshakeOk: true,
          hasUsableQuota: true,
          answeredModel: result.answeredModel ?? null,
          note: "A real model answered a real task in " + Math.round(result.ms / 1000) + "s" + (result.answeredModel != null ? " (" + result.answeredModel + ")" : " (the agent doesn't report which model)") + ". " + (acts ? "It also edited files itself, so it runs only with direct file access allowed, between a snapshot and a diff." : "THE-VEL runs its commands.") + acpNote + backingNote,
          tried,
        });
      }
      // The same for every way: stop, and try again when it resets. (Not for OpenCode's server: its
      // limits are per model, and the one-shot way may still reach a model that has allowance.)
      const u = result.unavailable;
      if (u !== undefined && u.state !== "BUSY" && way.transport !== "LOCAL-HTTP") {
        return record({
          state: connectionStateOf(u),
          transport: way.transport ?? "CLI-HEADLESS",
          way,
          handshakeOk,
          hasUsableQuota: false,
          answeredModel: result.answeredModel ?? null,
          unavailable: u,
          note: describeUnavailable(agent.name, u) + "." + acpNote + backingNote,
          tried,
        });
      }
    }
    return record({ state: "no way found", transport: null, way: null, handshakeOk, hasUsableQuota: false, answeredModel: null, note: (order.length === 1 ? "The one way its help allows gave no correct answer." : "None of the " + order.length + " ways its help allows gave a correct answer.") + acpNote + backingNote, tried });
  }
}
