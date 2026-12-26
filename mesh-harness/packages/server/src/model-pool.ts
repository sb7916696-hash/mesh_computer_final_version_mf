/**
 * Every model the connected agents can run, tested once and remembered.
 *
 * Token-efficient by design:
 * - Listing models is free, so every agent's list is read at start and every 15 minutes. A new
 *   model, a model that went away, an agent update, or paid models that appear (the user
 *   started paying) show up as changes.
 * - What can be known without a call is: price (0 = free), context, tools, reasoning and
 *   release date from the agent's own list, a speed/strength tier from the name, and the
 *   user's benchmark priors.
 * - Calls are tiny and rare: one test per quota group to prove the login works, inside a daily
 *   budget per agent, free and sign-in models only. A paid model is tested only when the user
 *   asks ("Check paid access"), as that costs money. Every test's token cost is kept.
 * - Free first: an agent whose only working models are free is used on free models only. Paid
 *   models are used once a paid test has passed and the user has allowed paid use.
 *
 * Daily time windows (an app with, say, one hour a day that starts on the first prompt): while
 * the window is unused or open, the router spends that model first; when it is used up the
 * model is set aside until the window resets at local midnight.
 */
import { execFile, spawn } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { promisify } from "node:util";
import { killTree } from "@harness-studio/harness";
import { agentEnv, agentFile, CLI_AGENTS, findCliAgents, type CliAgentDef } from "./agents.js";

let readyCache: { at: number; ready: Set<string> } | null = null;
/** Agents whose help lists the one-shot mode THE-VEL needs (cached for a minute). */
async function headlessReady(agentId: string): Promise<boolean> {
  if (readyCache === null || Date.now() - readyCache.at > 60_000) {
    readyCache = { at: Date.now(), ready: new Set((await findCliAgents()).filter((a) => a.ready).map((a) => a.id)) };
  }
  return readyCache.ready.has(agentId);
}
import { APP_REGISTRY } from "./desktop-scan.js";

const run = promisify(execFile);

export type Access = "free" | "login" | "paid" | "unknown";
export type Tier = "fast" | "balanced" | "strong";
export type ModelState = "new" | "priors only" | "processing" | "tested" | "failed" | "excluded" | "paid (not tested)";

export interface Probe {
  ok: boolean;
  at: number;
  ms: number;
  inputTokens: number | null;
  outputTokens: number | null;
  error?: string;
  /** The agent's version when it ran: a new version means it may be tested again. */
  agentVersion: string;
}

export interface PoolModel {
  key: string;
  agentId: string;
  modelId: string;
  label: string;
  access: Access;
  tier: Tier;
  quotaGroup: string;
  contextWindow: number | null;
  tools: boolean | null;
  reasoning: boolean | null;
  released: string | null;
  firstSeen: number;
  lastSeen: number;
  gone: boolean;
  state: ModelState;
  reason: string;
  probe?: Probe;
}

export interface PoolAgent {
  agentId: string;
  name: string;
  version: string;
  listedAt: number | null;
  listError: string | null;
  /** How models are listed: the agent's own command, or only the one its settings pick. */
  listing: "listed" | "configured only";
  paid: "none listed" | "listed, not tested" | "working" | "not working";
  allowPaid: boolean;
  /** Probes used today, for the budget. */
  spent: { day: string; probes: number; tokens: number };
  window?: { minutes: number; startedAt: number | null; day: string; usedUp: boolean };
}

export interface PoolChange {
  at: number;
  agentId: string;
  text: string;
}

interface PoolFile {
  version: 1;
  /** autoVerifyChosen: the user set autoVerify themself (before that it is off: the connection proofs
   *  in router/connect.ts already test each agent, and a second test spent a second real prompt). */
  budget: { probesPerAgentPerDay: number; autoVerify: boolean; autoVerifyChosen?: boolean };
  agents: Record<string, PoolAgent>;
  models: Record<string, PoolModel>;
  changes: PoolChange[];
}

const TEST_PROMPT = "Reply with exactly the word PONG and nothing else.";
const PROBE_TIMEOUT_MS: Record<string, number> = { opencode: 360_000 };
/** A server that was busy or out of capacity: worth another try later, not a failure of the model. */
const BUSY = /\b503\b|no capacity|overloaded|high demand|try again|temporarily unavailable|rate.?limit|timed out|^No answer$/i;
const today = (now = Date.now()) => new Date(now).toLocaleDateString("en-CA");
const nextMidnight = (now = Date.now()) => {
  const d = new Date(now);
  d.setHours(24, 0, 0, 0);
  return d.getTime();
};

/** A rough tier from the model's name: no calls. */
export function tierOf(id: string, label = ""): Tier {
  const s = (id + " " + label).toLowerCase();
  if (/\b(opus|ultra|max)\b|-pro\b|\bpro\b|thinking|405b|235b|120b|\bo3\b|reasoner|-r1\b/.test(s) && !/\b(lite|mini|nano)\b/.test(s)) return "strong";
  if (/lite|mini|nano|flash|haiku|small|tiny|lightning|turbo|instant|\b[1-9]b\b|-low\b|\blow\b/.test(s)) return "fast";
  return "balanced";
}

/** Providers that run on this machine: no price, nothing to pay. */
const LOCAL_PROVIDERS = new Set(["ollama", "lmstudio", "llama.cpp", "llamacpp", "jan", "localai"]);

/**
 * Free only with a reason to believe it: a local runtime, "free" in the name, or a zero price
 * from OpenCode's own catalogue. A zero price anywhere else usually means no price was given
 * (a provider the user configured), so it counts as unknown: unused until checked, like paid.
 */
export function accessOf(id: string, label: string, provider: string, cost?: { input?: number; output?: number }): Access {
  if (LOCAL_PROVIDERS.has(provider.toLowerCase())) return "free";
  if (isFreeName(id, label)) return "free";
  const zero = cost !== undefined && (cost.input ?? -1) === 0 && (cost.output ?? -1) === 0;
  if (zero && (provider === "opencode" || provider === "opencode-zen")) return "free";
  if (cost !== undefined && !zero) return "paid";
  return "unknown";
}

const isFreeName = (id: string, label = "") => /(^|[-:_ /(])free\b|\(free\)/i.test(id + " " + label);

/** Models that share an account limit: one test proves the login for all of them. */
function groupOf(agentId: string, modelId: string, access: Access): string {
  const provider = modelId.includes("/") ? modelId.split("/")[0]! : modelId.split("-")[0]!;
  return agentId + ":" + provider + (access === "free" ? ":free" : access === "paid" ? ":paid" : "");
}

export async function textOf(file: string, args: string[], timeoutMs = 60_000): Promise<string> {
  const shell = /\.(cmd|bat)$/i.test(file);
  const q = (a: string) => (/[\s"]/.test(a) ? '"' + a.replace(/"/g, '\\"') + '"' : a);
  try {
    const { stdout, stderr } = shell
      ? await run([file, ...args].map(q).join(" "), { encoding: "utf-8", timeout: timeoutMs, windowsHide: true, maxBuffer: 64_000_000, shell: process.env.ComSpec ?? "cmd.exe" } as never)
      : await run(file, args, { encoding: "utf-8", timeout: timeoutMs, windowsHide: true, maxBuffer: 64_000_000 });
    return String(stdout) + String(stderr);
  } catch (e) {
    const err = e as { stdout?: string; stderr?: string; message?: string };
    const out = String(err.stdout ?? "") + String(err.stderr ?? "");
    if (out.trim() === "") throw new Error(err.message ?? "failed");
    return out;
  }
}

export type Listed = Omit<PoolModel, "key" | "firstSeen" | "lastSeen" | "gone" | "state" | "reason" | "probe">;

/** How each agent lists its models, read from its own help and output. */
const LISTERS: Record<string, (file: string) => Promise<Listed[]>> = {
  // `agy models`: one "id<TAB>label" per line. Every model comes with the Antigravity sign-in.
  "antigravity-cli": async (file) => {
    const out = await textOf(file, ["models"]);
    return out.split(/\r?\n/).flatMap((line) => {
      const m = /^([a-z0-9][\w.-]*)\t(.+)$/i.exec(line.trim());
      if (m === null) return [];
      const [, id, label] = m as unknown as [string, string, string];
      return [{ agentId: "antigravity-cli", modelId: id, label, access: "login" as Access, tier: tierOf(id, label), quotaGroup: "antigravity-cli:" + (id.split("-")[0] ?? id), contextWindow: null, tools: true, reasoning: /thinking|high|medium|low/i.test(id), released: null }];
    });
  },
  // `opencode models --verbose`: "provider/model" then that model's JSON, with its price.
  opencode: async (file) => {
    const out = await textOf(file, ["models", "--verbose"], 120_000);
    const models: Listed[] = [];
    const re = /^([\w.-]+\/[^\s{]+)\s*\r?\n(\{[\s\S]*?\r?\n\})/gm;
    for (const m of out.matchAll(re)) {
      let info: { name?: string; providerID?: string; cost?: { input?: number; output?: number }; limit?: { context?: number }; capabilities?: { toolcall?: boolean; reasoning?: boolean; output?: { text?: boolean } }; release_date?: string; status?: string };
      try {
        info = JSON.parse(m[2]!) as typeof info;
      } catch {
        continue;
      }
      if (info.status !== undefined && info.status !== "active") continue;
      const id = m[1]!;
      // Image, video and speech models can't do coding work.
      if (info.capabilities?.output?.text === false || /whisper|lyria|flux|imagine|tts|embed|image|video|speech|-audio/i.test(id)) continue;
      const access = accessOf(id, info.name ?? "", info.providerID ?? id.split("/")[0]!, info.cost);
      models.push({ agentId: "opencode", modelId: id, label: info.name ?? id, access, tier: tierOf(id, info.name ?? ""), quotaGroup: groupOf("opencode", id, access), contextWindow: info.limit?.context ?? null, tools: info.capabilities?.toolcall ?? null, reasoning: info.capabilities?.reasoning ?? null, released: info.release_date ?? null });
    }
    return models;
  },
};

export interface ProbeRunner {
  (agentId: string, file: string, modelId: string | null, signal: AbortSignal): Promise<{ ok: boolean; output: string; ms: number }>;
}

/** One tiny prompt through the agent's lightest headless mode, on a chosen model. */
export const runProbe: ProbeRunner = async (agentId, file, modelId, signal) => {
  const def = CLI_AGENTS.find((d) => d.id === agentId);
  if (def === undefined) throw new Error("Unknown agent " + agentId);
  const args = probeArgs(def, modelId);
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "thevel-probe-"));
  const started = Date.now();
  const shell = /\.(cmd|bat)$/i.test(file);
  const q = (a: string) => (/[\s"]/.test(a) ? '"' + a.replace(/"/g, '\\"') + '"' : a);
  return await new Promise((resolve) => {
    const child = shell
      ? spawn([file, ...args].map(q).join(" "), { cwd: dir, env: agentEnv(agentId, dir), windowsHide: true, shell: true, stdio: ["ignore", "pipe", "pipe"] })
      : spawn(file, args, { cwd: dir, env: agentEnv(agentId, dir), windowsHide: true, stdio: ["ignore", "pipe", "pipe"] });
    let output = "";
    const finish = (ok: boolean) => {
      try {
        fs.rmSync(dir, { recursive: true, force: true, maxRetries: 3, retryDelay: 300 });
      } catch { /* the OS cleans temp */ }
      resolve({ ok, output, ms: Date.now() - started });
    };
    const stop = () => {
      if (child.pid !== undefined) void killTree(child.pid).catch(() => child.kill());
    };
    // OpenCode's free models are slow to start (over three minutes seen here).
    const timer = setTimeout(stop, PROBE_TIMEOUT_MS[agentId] ?? 180_000);
    signal.addEventListener("abort", stop, { once: true });
    child.stdout?.on("data", (d: Buffer) => (output += d.toString()));
    child.stderr?.on("data", (d: Buffer) => (output += d.toString()));
    child.on("error", (e) => {
      clearTimeout(timer);
      output += e.message;
      finish(false);
    });
    child.on("close", () => {
      clearTimeout(timer);
      finish(/\bPONG\b/.test(output.replace(/Reply with exactly the word PONG/g, "")));
    });
  });
};

/** The lightest headless call each agent has, with machine-readable usage where it gives any. */
function probeArgs(def: CliAgentDef, modelId: string | null): string[] {
  switch (def.id) {
    case "antigravity-cli":
      return ["-p", TEST_PROMPT, "--output-format", "stream-json", "--mode", "plan", "--print-timeout", "150s", ...(modelId !== null ? ["--model", modelId] : [])];
    case "opencode":
      return ["run", "--format", "json", ...(modelId !== null ? ["-m", modelId] : []), TEST_PROMPT];
    case "codex":
      return ["exec", "--skip-git-repo-check", "--sandbox", "read-only", ...(modelId !== null ? ["-m", modelId] : []), TEST_PROMPT];
    case "claude-code":
      return ["-p", TEST_PROMPT, "--output-format", "json", "--permission-mode", "plan", ...(modelId !== null ? ["--model", modelId] : [])];
    default:
      return def.args(TEST_PROMPT, "read", "");
  }
}

/** Token counts from an agent's output, in the shapes these agents print. */
export function usageFrom(output: string): { input: number | null; output: number | null } {
  const input = /"input_tokens"\s*:\s*(\d+)/.exec(output) ?? /"input"\s*:\s*(\d+)/.exec(output);
  const out = /"output_tokens"\s*:\s*(\d+)/.exec(output) ?? /"output"\s*:\s*(\d+)/.exec(output);
  if (input !== null || out !== null) return { input: input !== null ? Number(input[1]) : null, output: out !== null ? Number(out[1]) : null };
  const total = /tokens used\s*\r?\n?\s*([\d,]+)/i.exec(output);
  if (total !== null) return { input: Number(total[1]!.replace(/,/g, "")), output: null };
  return { input: null, output: null };
}

/**
 * An agent's program, or null when this run doesn't know the agent: the pool keeps models of agents
 * found in earlier runs (by --help or the catalog), whose ids this run may not have. Assuming they
 * exist crashed THE-VEL at startup (2026-11-09).
 */
async function locateAgent(agentId: string): Promise<string | null> {
  const def = CLI_AGENTS.find((d) => d.id === agentId);
  return def === undefined ? null : agentFile(def);
}

export class ModelPool {
  private data: PoolFile;
  private timer: NodeJS.Timeout | null = null;
  private readonly running = new Set<string>();
  private readonly listeners = new Set<() => void>();
  private windowTimers = new Map<string, NodeJS.Timeout>();

  constructor(
    private readonly file: string | null,
    private readonly hooks: {
      /** Ids of this agent's sub-models in the router, to set aside when its window is used up. */
      setAside?: (agentId: string, reason: string, until: number | null) => void;
      probe?: ProbeRunner;
      /** An agent's model list; the agent's own command by default. */
      list?: (agentId: string, file: string) => Promise<Listed[] | null>;
      /** Where the agent's program is; the real lookup by default. */
      locate?: (agentId: string) => Promise<string | null>;
      version?: (agentId: string, file: string) => Promise<string>;
      now?: () => number;
    } = {},
  ) {
    this.data = this.load();
  }

  private now(): number {
    return this.hooks.now?.() ?? Date.now();
  }

  private load(): PoolFile {
    const empty: PoolFile = { version: 1, budget: { probesPerAgentPerDay: 3, autoVerify: false }, agents: {}, models: {}, changes: [] };
    if (this.file === null) return empty;
    try {
      const parsed = JSON.parse(fs.readFileSync(this.file, "utf-8")) as PoolFile;
      if (parsed.version !== 1) return empty;
      const budget = { ...empty.budget, ...parsed.budget };
      // The old default (on) was saved into every pool file; only a choice the user made stands.
      if (budget.autoVerifyChosen !== true) budget.autoVerify = false;
      return { ...empty, ...parsed, budget };
    } catch {
      return empty;
    }
  }

  private save(): void {
    for (const listener of this.listeners) listener();
    if (this.file === null) return;
    try {
      fs.mkdirSync(path.dirname(this.file), { recursive: true });
      const tmp = this.file + "." + crypto.randomBytes(4).toString("hex") + ".tmp";
      fs.writeFileSync(tmp, JSON.stringify(this.data, null, 1) + "\n");
      fs.renameSync(tmp, this.file);
    } catch { /* the pool is rebuilt from the agents' lists */ }
  }

  onChange(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  view(): { budget: PoolFile["budget"]; agents: PoolAgent[]; models: PoolModel[]; changes: PoolChange[]; running: string[] } {
    return { budget: this.data.budget, agents: Object.values(this.data.agents), models: Object.values(this.data.models), changes: this.data.changes.slice(-40), running: [...this.running] };
  }

  setBudget(budget: Partial<PoolFile["budget"]>): void {
    this.data.budget = { ...this.data.budget, ...budget };
    this.save();
  }

  /**
   * A connection proof (router/connect.ts) is a real test of the model it answered with: it is kept
   * as that model's test, so the pool never spends a second real prompt to learn the same thing.
   */
  recordProof(agentId: string, modelId: string | null, result: { ok: boolean; ms: number; error?: string }): void {
    const agent = this.data.agents[agentId];
    if (agent === undefined) return;
    const wanted = modelId ?? "default";
    const models = Object.values(this.data.models).filter((m) => m.agentId === agentId && !m.gone && (m.modelId === wanted || m.modelId === wanted.replace(/ \(requested.*$/, "")));
    for (const m of models) {
      m.probe = { ok: result.ok, at: this.now(), ms: result.ms, inputTokens: null, outputTokens: null, agentVersion: agent.version, ...(result.error !== undefined ? { error: result.error.slice(0, 300) } : {}) };
    }
    if (models.length === 0) return;
    this.note(agentId, models[0]!.label + (result.ok ? " answered" : " failed") + " THE-VEL's connection test in " + Math.round(result.ms / 1000) + "s (counted as its model test)");
    this.refreshStates(agentId);
    this.save();
  }

  allowPaid(agentId: string, allow: boolean): void {
    const agent = this.data.agents[agentId];
    if (agent === undefined) return;
    agent.allowPaid = allow;
    this.refreshStates(agentId);
    this.save();
  }

  /** Sets an agent's daily time window, in minutes (0 = none). */
  setWindow(agentId: string, minutes: number): void {
    const agent = this.data.agents[agentId];
    if (agent === undefined) return;
    if (minutes <= 0) delete agent.window;
    else agent.window = { minutes, startedAt: agent.window?.startedAt ?? null, day: agent.window?.day ?? today(this.now()), usedUp: false };
    this.save();
  }

  private note(agentId: string, text: string): void {
    this.data.changes.push({ at: this.now(), agentId, text });
    if (this.data.changes.length > 200) this.data.changes.splice(0, this.data.changes.length - 200);
  }

  /** Re-reads every agent's model list. Free: no model is called. */
  async refresh(agentIds: string[] = CLI_AGENTS.filter((d) => d.acpOnly !== true).map((d) => d.id)): Promise<void> {
    for (const agentId of agentIds) {
      const def = CLI_AGENTS.find((d) => d.id === agentId);
      if (def === undefined) continue;
      const file = await (this.hooks.locate ?? ((id) => locateAgent(id)))(agentId);
      if (file === null) continue;
      // An agent with no one-shot mode (Freebuff) can't be tested or run headless: it is
      // recorded, for its daily window, and reached as an MCP worker instead.
      if (this.hooks.locate === undefined && !(await headlessReady(agentId))) {
        const registryWindow = APP_REGISTRY.find((a) => a.cli === agentId)?.quotaWindow;
        const known = this.data.agents[agentId];
        this.data.agents[agentId] = { agentId, name: def.name, version: known?.version ?? "?", listedAt: this.now(), listError: "No one-shot mode, so it can't take prompts directly. It works as an MCP worker while it is open.", listing: "configured only", paid: "none listed", allowPaid: false, spent: known?.spent ?? { day: today(this.now()), probes: 0, tokens: 0 }, ...(known?.window !== undefined ? { window: known.window } : registryWindow !== undefined ? { window: { minutes: registryWindow.minutes, startedAt: null, day: today(this.now()), usedUp: false } } : {}) };
        for (const m of Object.values(this.data.models)) if (m.agentId === agentId) delete this.data.models[m.key];
        continue;
      }
      const version = await (this.hooks.version ?? ((_, f) => textOf(f, ["--version"], 20_000).then((t) => t.trim().split(/\r?\n/).pop()?.slice(0, 60) ?? "?").catch(() => "?")))(agentId, file);
      const registryWindow = APP_REGISTRY.find((a) => a.cli === agentId)?.quotaWindow;
      const agent: PoolAgent = this.data.agents[agentId] ?? { agentId, name: def.name, version, listedAt: null, listError: null, listing: LISTERS[agentId] !== undefined ? "listed" : "configured only", paid: "none listed", allowPaid: false, spent: { day: today(this.now()), probes: 0, tokens: 0 }, ...(registryWindow !== undefined ? { window: { minutes: registryWindow.minutes, startedAt: null, day: today(this.now()), usedUp: false } } : {}) };
      if (agent.version !== version && agent.listedAt !== null) {
        this.note(agentId, def.name + " updated: " + agent.version + " → " + version + ". Its models may be tested again.");
      }
      agent.version = version;
      this.data.agents[agentId] = agent;
      const lister = LISTERS[agentId];
      let listed: Listed[];
      try {
        const given = this.hooks.list !== undefined ? await this.hooks.list(agentId, file) : null;
        listed = given !== null ? given : lister !== undefined ? await lister(file) : [{ agentId, modelId: "default", label: def.name + " (the model its own settings pick)", access: "unknown", tier: "balanced", quotaGroup: agentId + ":default", contextWindow: null, tools: true, reasoning: null, released: null }];
        agent.listError = null;
      } catch (e) {
        agent.listError = (e as Error).message.slice(0, 300);
        this.save();
        continue;
      }
      agent.listedAt = this.now();
      const seen = new Set<string>();
      const first = Object.values(this.data.models).every((m) => m.agentId !== agentId);
      const added: string[] = [];
      for (const l of listed) {
        const key = agentId + "/" + l.modelId;
        seen.add(key);
        const before = this.data.models[key];
        if (before === undefined) {
          this.data.models[key] = { ...l, key, firstSeen: this.now(), lastSeen: this.now(), gone: false, state: "new", reason: "" };
          added.push(l.label);
        } else {
          if (before.gone) this.note(agentId, l.label + " is back");
          if (before.access !== l.access && l.access === "paid") this.note(agentId, l.label + " is now listed as paid");
          this.data.models[key] = { ...before, ...l, lastSeen: this.now(), gone: false };
        }
      }
      for (const m of Object.values(this.data.models)) {
        if (m.agentId === agentId && !seen.has(m.key) && !m.gone) {
          m.gone = true;
          this.note(agentId, m.label + " is no longer listed");
        }
      }
      if (added.length > 0) this.note(agentId, first ? "Found " + added.length + " models" : "New: " + added.slice(0, 6).join(", ") + (added.length > 6 ? " and " + (added.length - 6) + " more" : ""));
      const paidListed = listed.some((l) => l.access === "paid" || (l.access === "unknown" && LISTERS[agentId] !== undefined));
      if (paidListed && agent.paid === "none listed") {
        agent.paid = "listed, not tested";
        if (!first) this.note(agentId, "Paid models appeared. They stay unused until you check paid access.");
      }
      if (!paidListed) agent.paid = "none listed";
      this.refreshStates(agentId);
    }
    this.save();
    if (this.data.budget.autoVerify) void this.verifyGroups().catch((e: unknown) => console.warn("THE-VEL: model tests stopped: " + (e as Error).message));
  }

  /** Each model's state from what is known: tested, priors only, paid and untested, or gone. */
  private refreshStates(agentId: string): void {
    const agent = this.data.agents[agentId];
    for (const m of Object.values(this.data.models)) {
      if (m.agentId !== agentId) continue;
      if (this.running.has(m.key)) continue;
      if (m.gone) [m.state, m.reason] = ["excluded", "No longer listed by " + (agent?.name ?? agentId)];
      else if (m.probe?.ok === true) [m.state, m.reason] = ["tested", "Answered a test prompt"];
      else if (m.probe !== undefined && BUSY.test(m.probe.error ?? "")) [m.state, m.reason] = ["priors only", "Busy when tested (" + (/no capacity|overloaded|high demand|\b503\b/i.exec(m.probe.error ?? "")?.[0] ?? "busy") + "); tried again later"];
      else if (m.probe !== undefined && /not logged in|log in|sign in/i.test(m.probe.error ?? "")) [m.state, m.reason] = ["failed", "Not signed in: open the agent in a terminal and sign in"];
      else if (m.probe !== undefined && /ECONNREFUSED|cannot connect/i.test(m.probe.error ?? "")) [m.state, m.reason] = ["failed", "Its local server isn't running"];
      else if (m.probe !== undefined && /timed out|^No answer$/i.test(m.probe.error ?? "")) [m.state, m.reason] = ["failed", "No answer within " + Math.round((m.probe.ms) / 1000) + "s"];
      else if (m.probe !== undefined) [m.state, m.reason] = ["failed", m.probe.error ?? "Didn't answer"];
      else if (m.access === "paid" && agent?.paid !== "working") [m.state, m.reason] = ["paid (not tested)", "Paid: unused until you check paid access, as testing it costs money"];
      else if (m.access === "unknown" && agent?.listing === "listed" && !(agent.allowPaid && agent.paid === "working")) [m.state, m.reason] = ["paid (not tested)", "No price given, so it may be billed: unused until you check paid access"];
      else {
        const group = Object.values(this.data.models).find((o) => o.quotaGroup === m.quotaGroup && o.probe?.ok === true);
        [m.state, m.reason] = ["priors only", group !== undefined ? "Not tested itself; " + group.label + " proved the same login works" : "Scored from its list details and name; tested on first real use"];
      }
    }
  }

  private spend(agentId: string): boolean {
    const agent = this.data.agents[agentId];
    if (agent === undefined) return false;
    if (agent.spent.day !== today(this.now())) agent.spent = { day: today(this.now()), probes: 0, tokens: 0 };
    if (agent.spent.probes >= this.data.budget.probesPerAgentPerDay) return false;
    agent.spent.probes++;
    return true;
  }

  /** Tests one model. Respects the daily budget; paid models only when allowed. */
  async test(key: string, opts: { force?: boolean } = {}): Promise<PoolModel | undefined> {
    const m = this.data.models[key];
    if (m === undefined || this.running.has(key)) return m;
    const agent = this.data.agents[m.agentId];
    if (agent === undefined) return m;
    const mayCost = m.access === "paid" || (m.access === "unknown" && agent.listing === "listed");
    if (mayCost && !agent.allowPaid) {
      [m.state, m.reason] = ["paid (not tested)", "Paid: allow paid use for " + agent.name + " first"];
      this.save();
      return m;
    }
    if (!opts.force && m.probe !== undefined && m.probe.agentVersion === agent.version) return m;
    if (!this.spend(m.agentId)) {
      m.reason = "Today's test budget for " + agent.name + " is used up (" + this.data.budget.probesPerAgentPerDay + " a day)";
      this.save();
      return m;
    }
    const file = await (this.hooks.locate ?? ((id) => locateAgent(id)))(m.agentId);
    if (file === null) return m;
    this.running.add(key);
    [m.state, m.reason] = ["processing", "Sending a one-line test prompt"];
    this.save();
    try {
      const result = await (this.hooks.probe ?? runProbe)(m.agentId, file, m.modelId === "default" ? null : m.modelId, AbortSignal.timeout(200_000));
      const usage = usageFrom(result.output);
      m.probe = { ok: result.ok, at: this.now(), ms: result.ms, inputTokens: usage.input, outputTokens: usage.output, agentVersion: agent.version, ...(result.ok ? {} : { error: result.output.replace(/\s+/g, " ").trim().slice(-300) || "No answer" }) };
      agent.spent.tokens += (usage.input ?? 0) + (usage.output ?? 0);
      if (mayCost) agent.paid = result.ok ? "working" : agent.paid === "working" ? "working" : "not working";
      this.note(m.agentId, m.label + (result.ok ? " answered" : " failed") + " in " + Math.round(result.ms / 1000) + "s" + (usage.input !== null ? ", " + (usage.input + (usage.output ?? 0)).toLocaleString("en-US") + " tokens" : ""));
    } finally {
      this.running.delete(key);
      this.refreshStates(m.agentId);
      this.save();
    }
    return m;
  }

  /** One test per quota group that has none yet: the cheapest model in it, free or sign-in only. */
  async verifyGroups(): Promise<void> {
    const groups = new Map<string, PoolModel[]>();
    for (const m of Object.values(this.data.models)) {
      if (m.gone || m.access === "paid" || (m.access === "unknown" && this.data.agents[m.agentId]?.listing === "listed")) continue;
      groups.set(m.quotaGroup, [...(groups.get(m.quotaGroup) ?? []), m]);
    }
    const order: Record<Tier, number> = { fast: 0, balanced: 1, strong: 2 };
    for (const models of groups.values()) {
      // A group tested on this version of its agent is done; an update means one more test.
      if (models.some((m) => m.probe !== undefined && m.probe.agentVersion === this.data.agents[m.agentId]?.version && !BUSY.test(m.probe.error ?? ""))) continue;
      // Cheapest first: the fastest tier, then a low, lite, mini or nano variant, then tool support.
      const light = (x: PoolModel) => (/(^|[-_ /])(low|lite|mini|nano|small)([-_ ]|$)/i.test(x.modelId) ? 0 : /(^|[-_ /])(high|max|xhigh)([-_ ]|$)/i.test(x.modelId) ? 2 : 1);
      const pick = [...models].sort((a, b) => order[a.tier] - order[b.tier] || light(a) - light(b) || (b.tools === true ? 1 : 0) - (a.tools === true ? 1 : 0))[0];
      if (pick !== undefined) await this.test(pick.key);
    }
  }

  /** With the user's OK: one test of the cheapest paid model per paid group. */
  async checkPaid(agentId: string): Promise<void> {
    this.allowPaid(agentId, true);
    const groups = new Map<string, PoolModel>();
    for (const m of Object.values(this.data.models)) {
      if (m.agentId === agentId && (m.access === "paid" || m.access === "unknown") && !m.gone && !groups.has(m.quotaGroup)) groups.set(m.quotaGroup, m);
    }
    for (const m of groups.values()) await this.test(m.key, { force: true });
  }

  /** The models the router may use for an agent: free and sign-in first; paid only once proven and allowed. */
  usableModels(agentId: string, limit = 6): PoolModel[] {
    const agent = this.data.agents[agentId];
    const order: Record<Tier, number> = { strong: 0, balanced: 1, fast: 2 };
    return Object.values(this.data.models)
      .filter((m) => m.agentId === agentId && !m.gone && m.state !== "failed" && m.state !== "paid (not tested)" && (m.access === "free" || m.access === "login" || (m.access === "unknown" && agent?.listing !== "listed") || (agent?.allowPaid === true && agent.paid === "working")))
      .sort((a, b) => Number(b.probe?.ok === true) - Number(a.probe?.ok === true) || Number(a.access === "paid") - Number(b.access === "paid") || Number(b.tools === true) - Number(a.tools === true) || order[a.tier] - order[b.tier])
      .slice(0, limit);
  }

  // ---- daily time windows ----

  private windowOf(agentId: string): PoolAgent["window"] | undefined {
    const agent = this.data.agents[agentId];
    const w = agent?.window;
    if (w === undefined) return undefined;
    if (w.day !== today(this.now())) {
      agent!.window = { minutes: w.minutes, startedAt: null, day: today(this.now()), usedUp: false };
      this.save();
    }
    return agent!.window;
  }

  /** True while an agent's daily window is unused or open: it should be spent first. */
  spendFirst(agentId: string): boolean {
    const w = this.windowOf(agentId);
    if (w === undefined || w.usedUp) return false;
    if (w.startedAt !== null && this.now() - w.startedAt >= w.minutes * 60_000) {
      this.expire(agentId);
      return false;
    }
    return true;
  }

  /** Minutes left today, or null when the agent has no window. */
  minutesLeft(agentId: string): number | null {
    const w = this.windowOf(agentId);
    if (w === undefined) return null;
    if (w.usedUp) return 0;
    if (w.startedAt === null) return w.minutes;
    return Math.max(0, Math.ceil((w.minutes * 60_000 - (this.now() - w.startedAt)) / 60_000));
  }

  /** Called when the router sends real work to an agent: the first prompt starts its window. */
  noteUse(agentId: string): void {
    const w = this.windowOf(agentId);
    if (w === undefined || w.startedAt !== null || w.usedUp) return;
    w.startedAt = this.now();
    this.note(agentId, (this.data.agents[agentId]?.name ?? agentId) + "'s daily " + w.minutes + "-minute window started; it is used first until the time runs out");
    const left = w.minutes * 60_000;
    const timer = setTimeout(() => this.expire(agentId), left);
    timer.unref();
    this.windowTimers.set(agentId, timer);
    this.save();
  }

  private expire(agentId: string): void {
    const w = this.data.agents[agentId]?.window;
    if (w === undefined || w.usedUp) return;
    w.usedUp = true;
    const name = this.data.agents[agentId]?.name ?? agentId;
    this.note(agentId, name + "'s daily window is used up; the next model takes over until midnight");
    this.hooks.setAside?.(agentId, name + "'s daily " + w.minutes + "-minute window is used up", nextMidnight(this.now()));
    this.save();
  }

  /** Re-lists every 15 minutes, so new models, updates and paid models are noticed. */
  watch(intervalMs = 15 * 60_000): void {
    if (this.timer !== null) return;
    void this.refresh().catch(() => undefined);
    this.timer = setInterval(() => void this.refresh().catch(() => undefined), intervalMs);
    this.timer.unref();
  }

  stop(): void {
    if (this.timer !== null) clearInterval(this.timer);
    this.timer = null;
    for (const t of this.windowTimers.values()) clearTimeout(t);
  }
}
