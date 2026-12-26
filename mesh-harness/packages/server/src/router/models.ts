/**
 * The router picks a MODEL for each prompt; THE-VEL is the head and runs every tool.
 *
 * Candidates, best first for the prompt's level:
 *  1. direct models: every model THE-VEL can call itself (OpenCode Zen, OpenRouter, Groq,
 *     Gemini, local Ollama / LM Studio…), with real tool calls. Free and local first; paid ones
 *     only when the user allowed paid use. These do most of the work: fast and streaming.
 *  2. CLI models in text-command mode (agy, Codex, Claude Code): the agent only thinks, THE-VEL
 *     runs the commands it writes (cli-text.ts). Slower: every step is a CLI call.
 *  3. last resort: a CLI agent doing the whole task with its own tools (router.ts).
 *
 * A model keeps the prompt for all its steps. If it fails before saying anything (a limit, busy,
 * a dropped connection), it rests and the next model takes the same step with the whole
 * conversation, tool calls and results included.
 */
import type { HarnessModelRequest, ModelInfo, ProviderAdapter, ProviderAuthContext, ProviderEvent } from "@harness-studio/providers";
import { classifyUnavailable, describeUnavailable, type Unavailable } from "./availability.js";
import type { CanonicalMessage } from "@harness-studio/shared";
import { buildHandoff, hasWorkSoFar, renderHandoff, type TaskHandoff } from "@harness-studio/harness";
import { tierOf, type Tier } from "../model-pool.js";
import { cliTextStream, type Way } from "./cli-text.js";
import { wayMayAct } from "./connect.js";
import { openCodeServerStream } from "./opencode-server.js";
import { acpBrainStream } from "./acp-brain.js";
import { mcpAgentStream } from "./mcp-agent.js";
import { ptyAgentStream } from "./pty-agent.js";
import { agentEnv } from "../agents.js";
import { describeChanges, diffSnapshot, takeSnapshot, type Snapshot } from "./snapshot.js";
import type { Connections } from "./connect.js";
import { taskBrief } from "./brief.js";
import { isConversation, ratePrompt, type Difficulty, type Rating } from "./rate.js";
import type { Router } from "./router.js";
import { DEFAULT_LIMITS, type RouterLimits } from "./settings.js";
import type { Runner } from "./transports.js";

export interface DirectModel {
  providerId: string;
  modelId: string;
  label: string;
  free: boolean;
  local: boolean;
  tools: boolean;
  contextWindow: number;
}

export type ModelCandidate =
  | { kind: "direct"; key: string; label: string; tier: Tier; score: number; why: string; model: DirectModel }
  | { kind: "cli-text"; key: string; label: string; tier: Tier; score: number; why: string; agentId: string; modelId: string | null; way: Way; acts: boolean }
  | { kind: "agent"; key: string; label: string; tier: Tier; score: number; why: string };

const FIT: Record<Difficulty, Record<Tier, number>> = {
  hard: { strong: 30, balanced: 15, fast: 0 },
  medium: { strong: 15, balanced: 30, fast: 10 },
  easy: { strong: 0, balanced: 15, fast: 30 },
};

/** A failure that isn't about availability (an empty or broken answer): this long before the next try. */
const FAILED_REST_MS = 10 * 60_000;

/** Who answers a candidate, and how it is reached: the honest label for the app and its records. */
function identityOf(c: ModelCandidate): { appId: string; modelId: string | null; transport: string } {
  if (c.kind === "direct") return { appId: c.model.providerId, modelId: c.model.modelId, transport: "API-KEY" };
  if (c.kind === "cli-text") return { appId: c.agentId, modelId: c.modelId, transport: c.way.transport ?? "CLI-HEADLESS" };
  const [agentId, ...rest] = c.key.replace(/#whole$/, "").split("/");
  return { appId: agentId!, modelId: rest.join("/") || null, transport: "CLI-AGENT (own tools)" };
}

export interface ModelSource {
  /** Every model THE-VEL can call itself, from the configured providers. */
  direct: () => Promise<DirectModel[]>;
  /** Paid direct models are used only when the user allowed it. */
  allowPaid: () => boolean;
  /** What the user lets the router spend (settings.ts). When given, it replaces `allowPaid`. */
  limits?: () => RouterLimits;
  /** Tokens providers reported today, and how many calls reported none (unknown is not zero). */
  tokensToday?: () => { tokens: number; unknownCalls: number };
}

/** Turns a direct model into something that can stream, the way the session resolves any provider. */
export type Resolve = (providerId: string, modelId: string) => Promise<{ adapter: ProviderAdapter; model: ModelInfo; auth: ProviderAuthContext }>;

export interface RouteState {
  /** This chat's own key: an agent's live ACP session belongs to one chat. */
  key: string;
  current: ModelCandidate | null;
  queue: ModelCandidate[];
  rating: Rating | null;
  /** The section of THE-VEL's system prompt written for the prompt in progress (brief.ts). */
  brief?: string;
  /** The prompt in progress is small talk: answered on the fast path, with no tools sent. */
  conversation?: boolean;
  /** Work done earlier in this prompt by a model that then gave out, for the next model to continue from. */
  handoffNote?: string;
  /** Saves the handoff (the session's store), when the session has one. */
  recordHandoff?: (handoff: TaskHandoff) => void;
  /** Tokens reported so far for the prompt in progress, against the user's per-task limit. */
  taskTokens?: number;
  /** Why the last model refused the request as too large, when one did. */
  contextFailure?: string;
  resolve: Resolve;
}

/** The newest message is the user's own words (a new prompt), not tool results. */
function isNewPrompt(messages: CanonicalMessage[]): boolean {
  const last = messages.at(-1);
  return last !== undefined && last.role === "user" && last.blocks.some((b) => b.kind === "text") && !last.blocks.some((b) => b.kind === "tool_result");
}

function lastUserText(messages: CanonicalMessage[]): string {
  for (const m of [...messages].reverse()) {
    if (m.role !== "user") continue;
    const text = m.blocks.flatMap((b) => (b.kind === "text" ? [b.text] : [])).join("\n").trim();
    if (text !== "") return text;
  }
  return "";
}

/** Parameter count in billions from a name like "lfm-3-1.7b" or "Xing4.0 29B A4B" (total, not active). */
export function paramsB(name: string): number | null {
  const sizes = [...name.matchAll(/(?:^|[^a-z0-9.])(\d+(?:\.\d+)?)\s*b(?![a-z0-9])/gi)].map((x) => Number(x[1]));
  return sizes.length === 0 ? null : Math.max(...sizes);
}

export class ModelRouter {
  private source: ModelSource | null = null;
  private cliRun: Runner | undefined;
  private connections: Connections | null = null;
  /** Whether an agent may edit the project with its own tools ("Require harness-owned writes"). */
  private policy: { mayActDirectly(agentId: string): boolean } = { mayActDirectly: () => false };

  constructor(private readonly router: Router) {}

  /** Why each model was left out of the last ranking, by reason. */
  private rejections = new Map<string, string[]>();
  /** Models of one provider whose quota ran out recently: a second one means the account's is gone. */
  private readonly quotaHits = new Map<string, Map<string, number>>();

  setSource(source: ModelSource): void {
    this.source = source;
  }

  /** What the user allows to be spent; paid use is off unless the source says otherwise. */
  private limits(): RouterLimits {
    if (this.source?.limits !== undefined) return this.source.limits();
    return { ...DEFAULT_LIMITS, allowPaid: this.source?.allowPaid() ?? false };
  }

  /** The user's token limits, checked before each call. Null: go on. Unknown token counts count as nothing. */
  private spendLimitReached(state: RouteState): string | null {
    const limits = this.limits();
    if (limits.maxTokensPerTask !== null && (state.taskTokens ?? 0) >= limits.maxTokensPerTask) {
      return "Stopped: this task has used " + (state.taskTokens ?? 0).toLocaleString() + " reported tokens, over its limit of " + limits.maxTokensPerTask.toLocaleString() + ". Raise the limit in the router settings to continue.";
    }
    if (limits.maxTokensPerDay !== null && this.source?.tokensToday !== undefined) {
      const today = this.source.tokensToday();
      if (today.tokens >= limits.maxTokensPerDay) {
        return "Stopped: " + today.tokens.toLocaleString() + " reported tokens were used today, over the daily limit of " + limits.maxTokensPerDay.toLocaleString() + (today.unknownCalls > 0 ? " (" + today.unknownCalls + " call(s) reported no tokens and are not counted)" : "") + ". Raise the limit in the router settings to continue.";
      }
    }
    return null;
  }

  /** "reason (n): a, b, c" per reason, for the message that says why nothing could take the task. */
  describeRejections(): string {
    return [...this.rejections.entries()]
      .map(([why, who]) => why + " (" + who.length + "): " + who.slice(0, 4).join(", ") + (who.length > 4 ? ", …" : ""))
      .slice(0, 8)
      .join("; ");
  }

  /**
   * Records that a model of a provider hit its quota. The first one is taken as that model's own
   * limit; a second, different model of the same provider within ten minutes means the allowance
   * belongs to the account, and the whole provider rests (so each remaining model isn't tried to find out).
   */
  private quotaIsAccountWide(providerId: string, modelKey: string): boolean {
    const hits = this.quotaHits.get(providerId) ?? new Map<string, number>();
    const now = Date.now();
    for (const [k, at] of hits) if (now - at > 10 * 60_000) hits.delete(k);
    hits.set(modelKey, now);
    this.quotaHits.set(providerId, hits);
    return hits.size >= 2;
  }

  /** The ways THE-VEL found to reach each CLI agent as a model (connect.ts). */
  setConnections(connections: Connections): void {
    this.connections = connections;
  }

  setPolicy(policy: { mayActDirectly(agentId: string): boolean }): void {
    this.policy = policy;
  }

  /** Replaces how CLI agents are run in text-command mode (tests). */
  setCliRunner(run: Runner): void {
    this.cliRun = run;
  }

  /** Every model for this level, best first. */
  async rank(level: Difficulty, opts: { conversation?: boolean } = {}): Promise<ModelCandidate[]> {
    const out: ModelCandidate[] = [];
    // Why each model was left out, by reason: the user is told when nothing can take the task.
    const rejected = new Map<string, string[]>();
    const reject = (why: string, who: string): void => {
      rejected.set(why, [...(rejected.get(why) ?? []), who]);
    };
    this.rejections = rejected;
    const limits = this.limits();
    if (this.source !== null) {
      let direct: DirectModel[] = [];
      try {
        direct = await this.source.direct();
      } catch { /* a provider list that failed leaves the others */ }
      for (const m of direct) {
        const name = m.providerId + "/" + m.modelId;
        if (!m.tools) {
          reject("no tool calling", name);
          continue;
        }
        if (limits.localOnly && !m.local) {
          reject("local-only mode is on", name);
          continue;
        }
        if (!m.free && !m.local && !limits.allowPaid) {
          reject("paid, and paid use is off", name);
          continue;
        }
        const key = name;
        const resting = this.router.restOf(key);
        if (resting !== undefined) {
          reject("resting until " + new Date(resting.until).toLocaleTimeString() + " (" + (resting.state ?? "failed") + ")", name);
          continue;
        }
        const tier = tierOf(m.modelId, m.label);
        let score = FIT[level][tier] + 20; // direct models: fast, real tool calls
        const parts = [tier, m.local ? "local" : m.free ? "free" : "paid"];
        // Very small models (under ~7B) rarely manage tool calls; keep them behind the rest.
        const size = paramsB(m.modelId + " " + m.label);
        if (size !== null && size < 7) {
          score -= 25;
          parts.push(size + "B: small for tool use");
        }
        const recent = this.router.recentUse(m.providerId);
        if (recent > 0) {
          score -= recent * 4;
          parts.push(m.providerId + " used " + recent + "× lately");
        }
        out.push({ kind: "direct", key, label: m.providerId + " · " + m.label, tier, score, why: parts.join(", "), model: m });
      }
    }
    // CLI models as plain thinkers.
    // Small talk never starts the agent scan: an agent already proved connected is enough.
    const agents = opts.conversation === true ? null : await this.router.installed();
    for (const agent of this.router.poolAgents()) {
      // Only agents THE-VEL has connected itself: it found a way their help allows and saw it work.
      const way = this.connections?.wayFor(agent.agentId) ?? null;
      if (limits.localOnly) {
        reject("local-only mode is on", agent.name);
        continue;
      }
      if (way === null || (agents !== null && !agents.some((a) => a.id === agent.agentId && a.ready))) {
        reject("not connected (no proved way in)", agent.name);
        continue;
      }
      // A way with no read-only mode lets the agent edit files itself: only with the user's say-so.
      const acts = wayMayAct(way);
      if (acts && !this.policy.mayActDirectly(agent.agentId)) {
        reject("would edit files itself, and direct file access is off", agent.name);
        continue;
      }
      // The proof answered with the agent's own default model (agy: its listed Gemini models gave
      // empty answers): that is the candidate, ranked as its best tier.
      if (way.model === null && way.transport !== "LOCAL-HTTP") {
        const key = agent.agentId + "/default";
        const defaultRest = this.router.restOf(key);
        if (defaultRest !== undefined) reject("resting until " + new Date(defaultRest.until).toLocaleTimeString() + " (" + (defaultRest.state ?? "failed") + ")", agent.name);
        else {
          const recent = this.router.recentUse(agent.agentId);
          out.push({ kind: "cli-text", key, label: agent.name + " · its default model", tier: "balanced", score: FIT[level].balanced + 10 - recent * 4, why: "the model " + agent.name + " was proved with on this start" + (acts ? "; may also edit files itself: snapshot first" : "; THE-VEL runs its commands"), agentId: agent.agentId, modelId: null, way, acts });
        }
        continue;
      }
      for (const m of this.router.poolModels(agent.agentId)) {
        const modelRest = this.router.restOf(m.key);
        if (modelRest !== undefined) {
          reject("resting until " + new Date(modelRest.until).toLocaleTimeString() + " (" + (modelRest.state ?? "failed") + ")", agent.name + "/" + m.modelId);
          continue;
        }
        // Through OpenCode's server only its own Zen models: its google / openrouter / groq models
        // run on the user's API keys, which the router doesn't use.
        // Through OpenCode's server: its free models (Zen, and the free ones on the user's own keys).
        if (way.transport === "LOCAL-HTTP" && m.access !== "free") continue;
        // The model the proof answered with goes first.
        let score = FIT[level][m.tier] + (way.model === m.modelId ? 10 : 0);
        const recent = this.router.recentUse(agent.agentId);
        score -= recent * 4;
        out.push({ kind: "cli-text", key: m.key, label: agent.name + " · " + m.label, tier: m.tier, score, why: m.tier + ", " + agent.name + (acts ? " (may also edit files itself: snapshot first)" : " (THE-VEL runs its commands)"), agentId: agent.agentId, modelId: m.modelId === "default" ? null : m.modelId, way, acts });
      }
    }
    out.sort((a, b) => b.score - a.score);
    // Last resort: an agent doing the whole task itself, only if the user let it edit files.
    if (opts.conversation === true || limits.localOnly) return out;
    for (const c of this.router.rank(level).filter((r) => this.policy.mayActDirectly(r.model.agentId)).slice(0, 3)) {
      out.push({ kind: "agent", key: c.model.key + "#whole", label: c.model.agentId + " · " + c.model.label + " (whole task)", tier: c.model.tier, score: -100, why: "last resort: the agent does the whole task with its own tools" });
    }
    return out;
  }

  /** The model chosen for the prompt in progress, per session loop. */
  stream(state: RouteState, req: HarnessModelRequest, cwd: string, signal: AbortSignal): AsyncIterable<ProviderEvent> {
    return this.run(state, req, cwd, signal);
  }

  private async *run(state: RouteState, req: HarnessModelRequest, cwd: string, signal: AbortSignal): AsyncGenerator<ProviderEvent> {
    if (isNewPrompt(req.messages) || state.current === null) {
      // Fast path: small talk doesn't wait for the agents to be prepared, scan anything, get a
      // task brief or carry THE-VEL's tool schemas.
      const chat = isNewPrompt(req.messages) && isConversation(lastUserText(req.messages));
      state.conversation = chat;
      if (!chat) {
        const step = this.router.preparationStep();
        if (step !== null) yield { type: "thinking-delta", text: "Getting the models on this device ready: " + step + "…\n" };
        await this.router.waitUntilReady();
      }
      const rating: Rating = chat ? { level: "easy", confidence: 1, why: ["conversation: fast path, no tools sent"] } : ratePrompt(lastUserText(req.messages));
      state.rating = rating;
      delete state.handoffNote;
      delete state.contextFailure;
      state.taskTokens = 0;
      if (chat) delete state.brief;
      else state.brief = taskBrief(lastUserText(req.messages), rating);
      state.queue = await this.rank(rating.level, { conversation: chat });
      state.current = null;
      this.router.startDecision(lastUserText(req.messages), rating);
      yield { type: "thinking-delta", text: "Router: " + rating.level + " (" + rating.why.join("; ") + "). " + (state.queue.length === 0 ? "No model can take this right now: " + (this.describeRejections() || "none is connected") + "." : "Best: " + state.queue.slice(0, 3).map((c) => c.label).join(", ") + ".") + "\n" };
    }
    while (true) {
      // The user's token limits stop the work before another call is made, not after.
      const stop = this.spendLimitReached(state);
      if (stop !== null) {
        yield { type: "error", error: { kind: "invalid_request", detail: stop } };
        return;
      }
      // A model whose provider was set aside meanwhile (e.g. OpenRouter's daily allowance used up
      // by the model before it) is skipped, not tried again (2026-11-09: 8 tries after the first).
      while (state.current === null && state.queue.length > 0 && this.router.restOf(state.queue[0]!.key) !== undefined) state.queue.shift();
      const c = state.current ?? state.queue.shift();
      if (c === undefined) {
        // Too big for every model that was tried: say so in the words the loop reads, so it can shrink the request.
        if (state.contextFailure !== undefined) {
          yield { type: "error", error: { kind: "context_overflow", detail: "Every model that could take this refused it as too large (" + state.contextFailure + ")" } };
          return;
        }
        const resting = this.router.resting().slice(0, 3).map((r) => r.key + " (" + r.reason + ")").join(", ");
        const because = this.describeRejections();
        yield { type: "error", error: { kind: "invalid_request", detail: "No model can take this step. " + (resting !== "" ? "Resting after a limit or failure: " + resting + ". " : "") + (because !== "" ? "Left out: " + because + "." : "") } };
        return;
      }
      if (state.current === null) yield { type: "thinking-delta", text: "→ " + c.label + " (" + c.why + ")\n" };
      const started = Date.now();
      let emitted = false;
      let failure: (Unavailable & { failed?: false }) | { failed: true; reason: string } | null = null;
      const who = identityOf(c);
      // Who is answering, so the reply and its tokens are recorded under the real app and model.
      yield { type: "answered-by", ...who };
      const guard: GuardRef = {};
      try {
        // THE-VEL's own system prompt, plus the part written for this prompt, for whichever model.
        // The brief goes with the user's prompt, not into the system prompt: the system prompt and
        // tools must stay byte-for-byte the same between calls, or provider prompt caching misses.
        const brief = [state.brief, state.handoffNote].filter((p): p is string => p !== undefined).join("\n\n");
        const withBrief = state.conversation === true ? { ...req, tools: [] } : brief !== "" ? withTaskBrief(req, brief) : req;
        for await (const event of this.open(c, withBrief, cwd, signal, state.resolve, guard, state.key)) {
          if (!emitted && event.type === "error") {
            // From the error's status, structured kind and documented wording only.
            const u = classifyUnavailable(event.error, Date.now(), c.kind === "direct" ? c.model.providerId : undefined);
            if (u !== null) {
              failure = u;
              break;
            }
            // Any other error before the model said anything (a request it refused, an unknown model,
            // a CLI with no usable answer): the next model takes the step, instead of the turn ending.
            failure = { failed: true, reason: event.error.detail.replace(/\s+/g, " ").slice(0, 200) };
            break;
          }
          if (event.type === "text-delta" || event.type === "tool-call") emitted = true;
          // Tokens the provider or agent reported count against the task's limit; unknown adds nothing.
          if (event.type === "usage") state.taskTokens = (state.taskTokens ?? 0) + event.inputTokens + event.outputTokens;
          yield event;
        }
      } catch (e) {
        if (!emitted) failure = classifyUnavailable({ kind: "network", detail: (e as Error).message }) ?? { failed: true, reason: (e as Error).message.slice(0, 200) };
        else throw e;
      }
      // An agent that could edit files: what it really changed, even when it failed or was stopped.
      if (guard.report !== undefined) yield { type: "text-delta", text: ["", "", guard.report, ""].join("\n") };
      if (signal.aborted) return;
      if (failure === null) {
        this.router.clearStrikes(c.key);
        this.router.noteAnswer(c.key, c.kind, Date.now() - started, state.current === null);
        state.current = c;
        return;
      }
      if (failure.failed === true) {
        this.router.noteFailure(c.key, c.kind, "failed", failure.reason, Date.now() - started);
        this.router.rest(c.key, FAILED_REST_MS, "failed: " + failure.reason, undefined, { backoff: true });
        yield { type: "thinking-delta", text: "✗ " + c.label + ": no usable answer (" + failure.reason.slice(0, 120) + "). Next model takes this step…\n" };
        yield { type: "attempt-failed", reason: failure.reason, state: "failed" };
      } else {
        this.router.noteFailure(c.key, c.kind, failure.state, failure.reason, Date.now() - started);
        // Whose is the limit? Sign-in and billing belong to the account, so every model behind it
        // rests. A used-up allowance is the model's own when the provider says so (OpenCode Zen
        // limits each free model on its own), the account's when it says that (OpenRouter's
        // "free-models-per-day"), and when it says neither, the model's, until a second model of the
        // same provider runs out too (then the account's). A request too large for a model rests
        // nothing: the model is fine, only this request doesn't fit.
        const provider = who.appId;
        let account = failure.state === "AUTH" || failure.state === "BILLING_REQUIRED" || (failure.state === "QUOTA_EXHAUSTED" && failure.scope === "account");
        if (failure.state === "QUOTA_EXHAUSTED" && failure.scope !== "account" && failure.scope !== "model") account = this.quotaIsAccountWide(provider, c.key) || (c.kind === "direct" && failure.scope === undefined);
        if (c.kind !== "direct" && (failure.state === "AUTH" || failure.state === "BILLING_REQUIRED")) this.connections?.markUnavailable(provider, failure);
        if (failure.state === "CONTEXT_LIMIT") {
          state.contextFailure = failure.reason;
        } else {
          // Only waits THE-VEL chose (nothing from the provider) grow with repeated failures.
          const backoff = failure.basis === "assumed" && (failure.state === "BUSY" || failure.state === "RATE_LIMITED");
          this.router.rest(account ? provider + "/*" : c.key, failure.until - Date.now(), failure.state + ": " + failure.reason, failure.state, { backoff });
        }
        yield { type: "thinking-delta", text: "✗ " + describeUnavailable(c.label, failure) + ". Next model takes this step…\n" };
        yield { type: "attempt-failed", reason: failure.reason, state: failure.state };
      }
      // The next model continues this task; it is told what the one before it already did.
      this.noteHandoff(state, req, cwd, who, failure.failed === true ? "it failed: " + failure.reason : failure.state + ": " + failure.reason);
      state.current = null;
    }
  }

  private noteHandoff(state: RouteState, req: HarnessModelRequest, cwd: string, from: { appId: string; modelId: string | null }, reason: string): void {
    if (state.conversation === true || !hasWorkSoFar(req.messages)) return;
    try {
      const handoff = buildHandoff({ sessionId: state.key, history: req.messages, workspaceRoot: cwd, from: { providerId: from.appId, modelId: from.modelId ?? "default" }, reason });
      state.handoffNote = "<handoff>\n" + renderHandoff(handoff) + "\n</handoff>";
      state.recordHandoff?.(handoff);
    } catch { /* a handoff that can't be built never stops the fallback */ }
  }

  private open(c: ModelCandidate, req: HarnessModelRequest, cwd: string, signal: AbortSignal, resolve: Resolve, guard: GuardRef = {}, sessionKey = "default"): AsyncIterable<ProviderEvent> {
    if (c.kind === "direct") {
      return (async function* () {
        const { adapter, model, auth } = await resolve(c.model.providerId, c.model.modelId);
        yield* adapter.stream({ ...req, model: model.id }, auth, signal);
      })();
    }
    if (c.kind === "cli-text") {
      const way = c.acts ? { ...c.way, mayAct: true } : c.way;
      const stream = () =>
        this.cliRun !== undefined
          ? cliTextStream(c.agentId, c.modelId, req, cwd, signal, this.cliRun, way)
          : way.transport === "LOCAL-HTTP"
            ? openCodeServerStream(c.modelId ?? "big-pickle", req, cwd, signal, way.structured)
            : way.transport === "CLI-ACP"
              ? acpBrainStream(sessionKey, c.agentId, c.modelId, req, cwd, signal)
              : way.transport === "MCP-SERVER" && way.file !== undefined
                ? mcpAgentStream(c.agentId, { file: way.file, args: way.args }, agentEnv(c.agentId, cwd), req, cwd, signal)
                : way.transport === "PTY" && way.file !== undefined
                  ? ptyAgentStream(c.agentId, { file: way.file, args: way.args }, agentEnv(c.agentId, cwd), req, cwd, signal)
                  : cliTextStream(c.agentId, c.modelId, req, cwd, signal, this.cliRun, way);
      // c.acts: the user allowed this agent direct file access, so a snapshot comes first.
      return c.acts ? guarded(stream, cwd, c.label, guard) : stream();
    }
    // The whole task, done by the agent itself: snapshot first, the real diff after.
    return guarded(() => this.router.route(req.messages, cwd, "edit", signal), cwd, c.label, guard);
  }
}

/** The request with the brief added to the user's latest prompt (a copy; history is untouched). */
function withTaskBrief(req: HarnessModelRequest, brief: string): HarnessModelRequest {
  const at = req.messages.map((m) => m.role === "user" && m.blocks.some((b) => b.kind === "text") && !m.blocks.some((b) => b.kind === "tool_result")).lastIndexOf(true);
  if (at < 0) return req;
  const messages = req.messages.map((m, i) => (i === at ? { ...m, blocks: [...m.blocks, { kind: "text" as const, text: "<harness_reminder>\n" + brief + "\n</harness_reminder>" }] } : m));
  return { ...req, messages };
}

/** Where a guarded run leaves its report when it can't hand it over itself (it failed or was stopped). */
interface GuardRef {
  report?: string;
}

/**
 * Runs an agent that may edit the project with its own tools: the folder is copied first, and
 * what really changed is reported after, from the comparison. With no copy, it doesn't run.
 */
async function* guarded(inner: () => AsyncIterable<ProviderEvent>, cwd: string, who: string, ref: GuardRef): AsyncGenerator<ProviderEvent> {
  let snap: Snapshot;
  try {
    snap = takeSnapshot(cwd);
  } catch (e) {
    yield { type: "error", error: { kind: "invalid_request", detail: "THE-VEL could not copy the folder before letting " + who + " edit it (" + (e as Error).message + "), so it was not run." } };
    return;
  }
  const report = (): string => {
    try {
      return describeChanges(who, snap, diffSnapshot(snap));
    } catch (e) {
      return "Could not verify what " + who + " changed: comparing the folder with snapshot " + snap.id + " failed (" + (e as Error).message + ").";
    }
  };
  let handedOver = false;
  try {
    for await (const event of inner()) {
      if (event.type === "finish") {
        // The report goes into the answer itself, before it ends.
        yield { type: "text-delta", text: ["", "", report(), ""].join("\n") };
        handedOver = true;
      }
      yield event;
    }
  } finally {
    if (!handedOver) ref.report = report();
  }
}
