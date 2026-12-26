/**
 * The router: query → router → a model on this device.
 *
 * Every CLI agent installed here brings its models (the model pool lists them, free and
 * sign-in first). For each prompt the router:
 *
 * 1. rates it easy, medium or hard (rate.ts);
 * 2. ranks every usable model on every agent for that level: its tier, the user's benchmark
 *    priors, whether it passed its test, an open daily window, and how recently its agent was
 *    used, so the work spreads over all agents instead of piling on one;
 * 3. runs the best one through its agent's best way in (ACP, then headless, then MCP worker).
 *    A way that fails to start falls through to the next way for the same model;
 * 4. on a limit, a busy server or a failure, rests that model and hands the same task, with the
 *    recent conversation, to the next model.
 *
 * No roles: every prompt is routed on its own.
 */
import type { CanonicalMessage } from "@harness-studio/shared";
import type { ProviderEvent } from "@harness-studio/providers";
import type { AgentAccess, FoundCliAgent } from "../agents.js";
import type { ModelPool, PoolModel, Tier } from "../model-pool.js";
import { classifyUnavailable, type Availability } from "./availability.js";
import { ratePrompt, type Difficulty, type Rating } from "./rate.js";
import { installedAgents, runAcp, runHeadless, waysFor, workerRunner, type Runner, type Transport } from "./transports.js";

export interface Candidate {
  model: PoolModel;
  score: number;
  why: string;
}

export interface Attempt {
  key: string;
  /** How it was reached: a direct model, a CLI as a plain model, or a CLI agent's own way in. */
  transport: Transport | "direct" | "cli-text" | "agent" | null;
  result: "answered" | "limit" | "busy" | "failed";
  detail: string;
  ms: number;
}

export interface Decision {
  at: number;
  prompt: string;
  rating: Rating;
  picked: string | null;
  tried: Attempt[];
}

interface Rest {
  until: number;
  reason: string;
  /** The availability state (availability.ts); absent for other failures. */
  state?: Availability;
}

/** A model that keeps failing, with no time from the provider, waits twice as long each time (up to this). */
const MAX_BACKOFF_MS = 30 * 60_000;
/** Failures further apart than this start the count again. */
const STRIKE_WINDOW_MS = 30 * 60_000;

interface Worker {
  id: string;
  name: string;
  lastSeen: number;
}

const FIT: Record<Difficulty, Record<Tier, number>> = {
  hard: { strong: 30, balanced: 15, fast: 0 },
  medium: { strong: 15, balanced: 30, fast: 10 },
  easy: { strong: 0, balanced: 15, fast: 30 },
};
/** Each pick of an agent in the last half hour costs this much, so others get turns. */
const SPREAD_PENALTY = 8;
const SPREAD_WINDOW_MS = 30 * 60_000;
const MAX_CANDIDATES = 6;
/** One attempt may take this long in all… */
const ATTEMPT_MS = 6 * 60_000;
/** …and go this long without printing anything, before it counts as busy and the next one tries. */
const IDLE_MS = 3 * 60_000;
/** One model gets this long over all its ways in, so a slow one can't hold a prompt for long. */
const MODEL_BUDGET_MS = 5 * 60_000;
/** ACP streams as it works, so silence there means stuck sooner. */
const IDLE_ACP_MS = 2 * 60_000;
/** A first prompt waits this long at most for startup, then goes with whatever is ready. */
const PREPARE_WAIT_MS = 45_000;
/** Busy or a dropped connection: one more try of the same model after this, before handing over. */
const RETRY_AFTER_MS = 15_000;
/** Dropped connections and timeouts from the agent's side: worth a quick retry, like busy. */
const NETWORK = /ECONNRESET|ETIMEDOUT|ENOTFOUND|EAI_AGAIN|socket hang up|fetch failed|network error|connection (?:reset|refused|closed)/i;

/** A reply that is only a tool call the agent printed instead of making, not an answer. */
const RAW_TOOL_CALL = /^\s*(?:<tool_call>|<function=|<\|tool_call|\{\s*"(?:tool|name|function)"\s*:)/i;
/** The agent refused itself a tool it needed (headless agents can't ask). */
const DENIED = /auto-denied|permission denied for tool|not allowed to run|requires approval/i;
const NOT_SIGNED_IN = /not logged in|please run \/login|log ?in required|unauthori[sz]ed|authentication (?:failed|required)/i;

/** The recent conversation, so a model taking over (or a new turn) knows what came before. */
export function envelopeFor(messages: CanonicalMessage[], maxChars = 6_000): { task: string; prompt: string } {
  const texts = messages
    .map((m) => ({ role: m.role, text: m.blocks.flatMap((b) => (b.kind === "text" ? [b.text] : [])).join("\n").trim() }))
    .filter((m) => m.text !== "");
  let lastUser = -1;
  texts.forEach((m, i) => {
    if (m.role === "user") lastUser = i;
  });
  const prompt = lastUser >= 0 ? texts[lastUser]!.text : "";
  const earlier: string[] = [];
  let used = 0;
  for (const m of texts.slice(0, Math.max(0, lastUser)).reverse()) {
    const line = (m.role === "user" ? "User: " : "Assistant: ") + m.text.slice(0, 2000);
    if (used + line.length > maxChars) break;
    earlier.unshift(line);
    used += line.length;
  }
  const task = earlier.length === 0
    ? prompt
    : "Earlier in this conversation (for context; do not redo finished work):\n\n" + earlier.join("\n\n") + "\n\n---\n\nThe user's request now:\n\n" + prompt;
  return { task, prompt };
}

export interface RouterHooks {
  /** A benchmark prior for a model (0..100), when the user's benchmark file has one. */
  prior?: (agentId: string, modelId: string, level: Difficulty) => number | undefined;
  now?: () => number;
  /** The installed agents and their ways in; the real scan by default. */
  agents?: () => Promise<FoundCliAgent[]>;
  /** Replaces how a way runs (tests). */
  runners?: Partial<Record<Transport, Runner>>;
}

export class Router {
  readonly decisions: Decision[] = [];
  private readonly rests = new Map<string, Rest>();
  private readonly strikes = new Map<string, { n: number; at: number }>();
  private readonly picks = new Map<string, number[]>();
  private readonly listeners = new Set<() => void>();
  private workers: { list: () => Worker[]; run: (agentId: string, task: string, signal: AbortSignal) => Promise<{ output: string; limitReached: boolean } | null> } | null = null;
  /** The model and way that answered last, for the session's "now on" line. */
  lastKey: string | null = null;
  lastTransport: Attempt["transport"] = null;

  constructor(private readonly pool: ModelPool, private readonly hooks: RouterHooks = {}) {}

  private preparing: { done: Promise<void>; step: () => string } | null = null;

  /** Work done at startup (scan, model lists, warm sessions) that a first prompt should wait for. */
  setPreparation(done: Promise<void>, step: () => string): void {
    this.preparing = { done, step };
    void done.finally(() => {
      this.preparing = null;
      this.changed();
    });
  }

  /** What startup is still doing, or null once every agent is ready. */
  preparationStep(): string | null {
    return this.preparing?.step() ?? null;
  }

  /** Time limits per attempt (tests shorten them). */
  limits = { modelBudgetMs: MODEL_BUDGET_MS, attemptMs: ATTEMPT_MS, idleMs: IDLE_MS, idleAcpMs: IDLE_ACP_MS, prepareWaitMs: PREPARE_WAIT_MS, retryAfterMs: RETRY_AFTER_MS };

  private now(): number {
    return this.hooks.now?.() ?? Date.now();
  }

  onChange(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  private changed(): void {
    for (const l of this.listeners) l();
  }

  /** Agents that pull tasks over MCP; one that asked for work in the last 90 s is connected. */
  setWorkers(workers: NonNullable<Router["workers"]>): void {
    this.workers = workers;
  }

  setRunner(transport: Transport, runner: Runner): void {
    this.hooks.runners = { ...this.hooks.runners, [transport]: runner };
  }

  private connectedWorkers(): Worker[] {
    return (this.workers?.list() ?? []).filter((w) => this.now() - w.lastSeen < 90_000);
  }

  // ---- resting models ----

  /**
   * Whether a model is resting. A rest on "<agent>/*" (its account's allowance used up, or not
   * signed in) covers every model behind that agent: checked before sending, not by failing again.
   */
  restOf(key: string): Rest | undefined {
    for (const k of [key, key.split("/")[0] + "/*"]) {
      const r = this.rests.get(k);
      if (r !== undefined && r.until <= this.now()) {
        this.rests.delete(k);
        continue;
      }
      if (r !== undefined) return r;
    }
    return undefined;
  }

  resting(): Array<{ key: string; until: number; reason: string; state?: Availability }> {
    return [...this.rests.keys()].flatMap((key) => {
      const r = this.rests.get(key);
      if (r === undefined || r.until <= this.now()) {
        this.rests.delete(key);
        return [];
      }
      return [{ key, ...r }];
    });
  }

  /**
   * Sets a model (or `provider/*`) aside. With `backoff`, the wait doubles on each failure within
   * half an hour (a busy server that stays busy isn't asked every two minutes). Only for waits THE-VEL
   * chose; a time the provider gave is never stretched.
   */
  rest(key: string, ms: number, reason: string, state?: Availability, opts: { backoff?: boolean } = {}): void {
    let wait = Math.max(1_000, ms);
    if (opts.backoff === true) {
      const prev = this.strikes.get(key);
      const n = prev !== undefined && this.now() - prev.at < STRIKE_WINDOW_MS ? prev.n + 1 : 1;
      this.strikes.set(key, { n, at: this.now() });
      wait = Math.min(MAX_BACKOFF_MS, wait * 2 ** (n - 1));
    }
    this.rests.set(key, { until: this.now() + wait, reason, ...(state !== undefined ? { state } : {}) });
    this.changed();
  }

  /** A model answered: its failure count starts again. */
  clearStrikes(key: string): void {
    this.strikes.delete(key);
  }

  wake(key: string): void {
    if (this.rests.delete(key)) this.changed();
  }

  // ---- for the model router (models.ts) ----

  private current: Decision | null = null;

  /** Recent uses of a provider or agent, for spreading the work. */
  recentUse(id: string): number {
    return this.recentPicks(id);
  }

  /** The installed agents: the real scan, or the list a test gives. */
  installed(): Promise<FoundCliAgent[]> {
    return (this.hooks.agents ?? installedAgents)();
  }

  poolAgents(): ReturnType<ModelPool["view"]>["agents"] {
    return this.pool.view().agents;
  }

  poolModels(agentId: string): PoolModel[] {
    return this.pool.usableModels(agentId, 40);
  }

  async waitUntilReady(): Promise<void> {
    if (this.preparing === null) return;
    await Promise.race([this.preparing.done, new Promise((r) => setTimeout(r, this.limits.prepareWaitMs))]);
  }

  startDecision(prompt: string, rating: Rating): Decision {
    const d: Decision = { at: this.now(), prompt: prompt.slice(0, 200), rating, picked: null, tried: [] };
    this.decisions.push(d);
    if (this.decisions.length > 50) this.decisions.splice(0, this.decisions.length - 50);
    this.current = d;
    return d;
  }

  /** A model answered a step; the first step of a prompt counts as its pick. */
  noteAnswer(key: string, kind: "direct" | "cli-text" | "agent", ms: number, first: boolean): void {
    if (!first) return;
    const who = key.split("/")[0]!;
    this.notePick(who);
    this.current?.tried.push({ key, transport: kind, result: "answered", detail: "", ms });
    if (this.current !== null) this.current.picked = key;
    this.lastKey = key;
    this.changed();
  }

  noteFailure(key: string, kind: "direct" | "cli-text" | "agent", fault: Availability | "failed", detail: string, ms: number): void {
    this.current?.tried.push({ key, transport: kind, result: fault === "QUOTA_EXHAUSTED" || fault === "RATE_LIMITED" || fault === "BILLING_REQUIRED" ? "limit" : fault === "BUSY" ? "busy" : "failed", detail: fault === "failed" ? detail : fault + ": " + detail, ms });
    this.changed();
  }

  // ---- spreading the work ----

  private recentPicks(agentId: string): number {
    const cutoff = this.now() - SPREAD_WINDOW_MS;
    const list = (this.picks.get(agentId) ?? []).filter((t) => t > cutoff);
    this.picks.set(agentId, list);
    return list.length;
  }

  private readonly everPicked = new Set<string>();

  private notePick(agentId: string): void {
    this.everPicked.add(agentId);
    this.picks.set(agentId, [...(this.picks.get(agentId) ?? []), this.now()]);
  }

  /** Every usable model on every agent, best first for this level. */
  rank(level: Difficulty): Candidate[] {
    const out: Candidate[] = [];
    for (const agent of this.pool.view().agents) {
      const recent = this.recentPicks(agent.agentId);
      for (const m of this.pool.usableModels(agent.agentId, 40)) {
        if (this.restOf(m.key) !== undefined) continue;
        const parts: string[] = [m.tier];
        let score = FIT[level][m.tier];
        const prior = this.hooks.prior?.(agent.agentId, m.modelId, level);
        if (prior !== undefined) {
          score += (prior - 50) / 2;
          parts.push("benchmark " + Math.round(prior));
        }
        if (m.probe?.ok === true) {
          score += 3;
          parts.push("tested");
          // For easy prompts a quick answer matters most.
          if (level === "easy") score -= Math.min(15, m.probe.ms / 20_000);
        }
        if (m.tools === true) score += 2;
        if (recent > 0) {
          score -= recent * SPREAD_PENALTY;
          parts.push(agent.name + " used " + recent + "× lately");
        } else if (!this.everPicked.has(agent.agentId)) {
          // Every agent gets its turn before measured results take over.
          score += 4;
          parts.push("not used yet");
        }
        if (this.pool.spendFirst(agent.agentId)) {
          score += 100;
          parts.push("daily window open: used first");
        }
        out.push({ model: m, score, why: parts.join(", ") });
      }
    }
    for (const w of this.connectedWorkers()) {
      const key = w.id + "/worker";
      if (this.restOf(key) !== undefined || out.some((c) => c.model.agentId === w.id)) continue;
      const recent = this.recentPicks(w.id);
      const first = this.pool.spendFirst(w.id);
      const model = { key, agentId: w.id, modelId: "worker", label: w.name + " (MCP worker)", access: "free", tier: "balanced", quotaGroup: w.id, contextWindow: null, tools: true, reasoning: null, released: null, firstSeen: 0, lastSeen: this.now(), gone: false, state: "tested", reason: "Connected over MCP" } as PoolModel;
      out.push({ model, score: FIT[level].balanced + 5 - recent * SPREAD_PENALTY + (first ? 100 : 0), why: "MCP worker, connected" + (first ? ", daily hours left: used first" : "") });
    }
    return out.sort((a, b) => b.score - a.score);
  }

  private runnerFor(transport: Transport): Runner {
    const given = this.hooks.runners?.[transport];
    if (given !== undefined) return given;
    if (transport === "acp") return runAcp;
    if (transport === "headless") return runHeadless;
    if (this.workers === null) throw new Error("No MCP workers");
    return workerRunner(this.workers.run);
  }

  /** Rates the prompt and tries the best models in turn until one answers. */
  async *route(messages: CanonicalMessage[], cwd: string, access: AgentAccess, signal: AbortSignal): AsyncGenerator<ProviderEvent> {
    const { task, prompt } = envelopeFor(messages);
    if (this.preparing !== null) {
      yield { type: "thinking-delta", text: "Getting the agents on this device ready: " + this.preparing.step() + "…\n" };
      await Promise.race([this.preparing.done, new Promise((r) => setTimeout(r, this.limits.prepareWaitMs))]);
    }
    const rating = ratePrompt(prompt);
    const decision: Decision = { at: this.now(), prompt: prompt.slice(0, 200), rating, picked: null, tried: [] };
    this.decisions.push(decision);
    if (this.decisions.length > 50) this.decisions.splice(0, this.decisions.length - 50);
    const ranked = this.rank(rating.level);
    const agents = await (this.hooks.agents ?? installedAgents)();
    const workers = new Set(this.connectedWorkers().map((w) => w.id));
    yield { type: "thinking-delta", text: "Router: " + rating.level + " (" + rating.why.join("; ") + "). " + (ranked.length === 0 ? "No model on this device is free right now." : "Best: " + ranked.slice(0, 3).map((c) => c.model.agentId + "/" + c.model.modelId).join(", ") + ".") + "\n" };
    if (ranked.length === 0) {
      const next = this.resting().sort((a, b) => a.until - b.until)[0];
      yield { type: "error", error: { kind: "invalid_request", detail: "Every model on this device is resting after a limit or failure" + (next !== undefined ? "; the first is back at " + new Date(next.until).toLocaleTimeString() + " (" + next.reason + ")" : "") + "." } };
      return;
    }

    for (const candidate of ranked.slice(0, MAX_CANDIDATES)) {
      if (signal.aborted) return;
      const m = candidate.model;
      const ways = m.modelId === "worker" ? (["worker"] as Transport[]) : waysFor(agents.find((a) => a.id === m.agentId), workers.has(m.agentId));
      if (ways.length === 0) {
        decision.tried.push({ key: m.key, transport: null, result: "failed", detail: "no way in", ms: 0 });
        continue;
      }
      this.notePick(m.agentId);
      this.pool.noteUse(m.agentId);
      let outcome: { kind: "answered" } | { kind: "limit" | "busy" | "failed"; detail: string } = { kind: "failed", detail: "no way in worked" };
      const queue: Transport[] = [...ways];
      let retried = false;
      const modelStarted = this.now();
      while (queue.length > 0) {
        const way = queue.shift()!;
        if (signal.aborted) return;
        if (this.now() - modelStarted > this.limits.modelBudgetMs) {
          outcome = { kind: "busy", detail: "no answer within " + Math.round(this.limits.modelBudgetMs / 60_000) + " min over every way in" };
          break;
        }
        yield { type: "thinking-delta", text: "→ " + m.agentId + " · " + m.label + " over " + way + (retried ? " (retry)" : "") + " (" + candidate.why + ")\n" };
        const started = this.now();
        let printed = "";
        let exit: { code: number | null; stderr: string } | null = null;
        // Each attempt has its own stop: the user's Stop, or a time limit that hands over.
        const attempt = new AbortController();
        const onStop = () => attempt.abort();
        signal.addEventListener("abort", onStop, { once: true });
        let timedOut: string | null = null;
        const overall = setTimeout(() => {
          timedOut = "no answer within " + Math.round(this.limits.attemptMs / 60_000) + " min";
          attempt.abort();
        }, this.limits.attemptMs);
        let idle: NodeJS.Timeout | null = null;
        const idleMs = way === "acp" ? this.limits.idleAcpMs : this.limits.idleMs;
        const touch = () => {
          if (idle !== null) clearTimeout(idle);
          idle = setTimeout(() => {
            timedOut = "silent for " + Math.round(idleMs / 60_000) + " min";
            attempt.abort();
          }, idleMs);
        };
        touch();
        try {
          for await (const chunk of this.runnerFor(way)({ agentId: m.agentId, model: m.modelId === "default" || m.modelId === "worker" ? null : m.modelId, task, cwd, access, signal: attempt.signal })) {
            touch();
            if (chunk.type === "text") {
              printed += chunk.text;
              yield { type: "text-delta", text: chunk.text };
            } else if (chunk.type === "note") yield { type: "thinking-delta", text: chunk.text + "\n" };
            else exit = { code: chunk.code, stderr: chunk.stderr };
            if (attempt.signal.aborted) break;
          }
        } catch (e) {
          exit = { code: 1, stderr: (e as Error).message };
        } finally {
          clearTimeout(overall);
          if (idle !== null) clearTimeout(idle);
          signal.removeEventListener("abort", onStop);
        }
        if (signal.aborted) {
          decision.tried.push({ key: m.key, transport: way, result: "failed", detail: "stopped by the user", ms: this.now() - started });
          return;
        }
        if (timedOut !== null && printed.trim() === "") {
          decision.tried.push({ key: m.key, transport: way, result: "busy", detail: timedOut, ms: this.now() - started });
          outcome = { kind: "busy", detail: timedOut };
          yield { type: "thinking-delta", text: "✗ " + way + ": " + timedOut + "; trying the next way in…\n" };
          continue;
        }
        // Only what the agent said about the run: lines that merely repeat the task are dropped,
        // so a task about "rate limits" is never mistaken for one.
        const own = (s: string) =>
          s
            .split(/\r?\n/)
            .filter((line) => {
              const l = line.replace(/^\s*(?:user|prompt|task)\s*:\s*/i, "").trim();
              return l.length < 12 || !task.includes(l);
            })
            .join("\n");
        // Availability is read from the agent's ERROR output only (stderr), never from what it
        // printed as its answer: the answer can repeat the user's own words ("rate limit"…).
        const errorTail = own(exit?.stderr ?? "").slice(-800);
        const rawCall = RAW_TOOL_CALL.test(printed) && printed.trim().length < 2000;
        const answered = !rawCall && printed.trim() !== "" && (exit === null || exit.code === 0 || printed.trim().length >= 400);
        const unavailable = answered ? null : classifyUnavailable({ detail: errorTail });
        if (unavailable?.state === "AUTH" || (NOT_SIGNED_IN.test(errorTail) && !answered)) outcome = { kind: "failed", detail: "not signed in" };
        else if (unavailable !== null && unavailable.state !== "BUSY") outcome = { kind: "limit", detail: unavailable.state + ": " + unavailable.reason };
        else if ((unavailable?.state === "BUSY" || NETWORK.test(errorTail)) && !answered) outcome = { kind: "busy", detail: unavailable?.reason ?? NETWORK.exec(errorTail)?.[0] ?? "busy" };
        else if (rawCall) outcome = { kind: "failed", detail: "printed a raw tool call instead of answering" };
        else if (DENIED.test(errorTail) && !answered) outcome = { kind: "failed", detail: "it denied itself a tool it needed (headless agents can't ask)" };
        else if (answered) outcome = { kind: "answered" };
        else outcome = { kind: "failed", detail: (exit !== null && exit.code !== 0 ? "exit " + exit.code + ": " : "") + (exit?.stderr ?? "").replace(/\s+/g, " ").trim().slice(-200) || "no answer" };
        decision.tried.push({ key: m.key, transport: way, result: outcome.kind, detail: outcome.kind === "answered" ? candidate.why : outcome.detail, ms: this.now() - started });
        // Busy or a dropped connection, not a limit: wait a moment and try the same model once more.
        if (outcome.kind === "busy" && !retried && printed.trim() === "") {
          retried = true;
          queue.unshift(way);
          yield { type: "thinking-delta", text: "… " + m.label + " is busy (" + outcome.detail + "); trying it again in " + Math.round(this.limits.retryAfterMs / 1000) + "s\n" };
          await new Promise((r) => setTimeout(r, this.limits.retryAfterMs));
          continue;
        }
        // A limit or a missing sign-in is the model's or account's, not the way's: no other way helps.
        if (outcome.kind !== "failed" || outcome.detail === "not signed in" || printed.trim() !== "") break;
        yield { type: "thinking-delta", text: "✗ " + way + " didn't work (" + outcome.detail + "); trying the next way in…\n" };
      }
      if (outcome.kind === "answered") {
        decision.picked = m.key;
        this.lastKey = m.key;
        this.lastTransport = decision.tried.at(-1)?.transport ?? null;
        this.changed();
        yield { type: "finish", reason: "stop" };
        return;
      }
      // A limit rests longest; busy and plain failures come back sooner.
      const ms = outcome.kind === "limit" ? 60 * 60_000 : outcome.kind === "busy" ? 2 * 60_000 : outcome.detail === "not signed in" ? 6 * 60 * 60_000 : 10 * 60_000;
      this.rest(m.key, ms, outcome.kind + ": " + outcome.detail);
      yield { type: "thinking-delta", text: "✗ " + m.agentId + " · " + m.label + ": " + outcome.kind + " (" + outcome.detail + "). Handing over to the next model…\n" };
    }
    this.changed();
    yield { type: "error", error: { kind: "invalid_request", detail: "Every model tried hit a limit or failed: " + decision.tried.map((t) => t.key + " (" + t.result + ")").join(", ") } };
  }
}
