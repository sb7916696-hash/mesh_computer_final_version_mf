/**
 * A CLI agent as THE-VEL's brain over ONE live ACP session (ladder step "CLI-ACP").
 *
 * Why: each one-shot run (`agy -p …`) starts the agent from nothing, re-sends the whole conversation
 * and its own ~25k-token hidden prompt, and prints only at the end: 70–200 s per step, silent. Over
 * ACP the agent starts once (agy: 10.6 s) and keeps the conversation, so each later step sends only
 * what is new (THE-VEL's tool results), and its thoughts stream as they come. Measured on this
 * machine (2026-11-08): step 1 83.6 s, step 2 33.5 s, in the same session.
 *
 * THE-VEL stays the head: the agent's requests to edit, delete or run anything are refused (reading
 * and searching are allowed, they change nothing), and a refusal no longer ends the turn with an
 * empty answer as it does in headless mode: the agent carries on and replies with commands that
 * THE-VEL runs with its own tools, permissions and checkpoints.
 */
import crypto from "node:crypto";
import type { HarnessModelRequest, ProviderEvent } from "@harness-studio/providers";
import type { CanonicalMessage } from "@harness-studio/shared";
import { AcpClient } from "../acp.js";
import { acpCommand, agentEnv } from "../agents.js";
import { parseReply, parseStructured, textModePrompt } from "./cli-text.js";

/** Kinds of the agent's own tool requests that change nothing, so they are allowed. */
const SAFE_KINDS = new Set(["read", "search", "think", "fetch"]);
/**
 * A chat's live session stays open while THE-VEL runs (the user doesn't want agents cut off and
 * reconnected); only after this long unused is it closed, and at most MAX_LIVE are kept.
 */
const IDLE_CLOSE_MS = 3 * 60 * 60_000;
const MAX_LIVE = 8;

interface Brain {
  client: AcpClient;
  cwd: string;
  /** How many of the conversation's messages the agent has already been given. */
  sent: number;
  model: string | null;
  idle: NodeJS.Timeout | null;
  /** Thoughts and refusals of the step in progress, streamed to the user. */
  progress: Array<{ kind: "thought" | "note"; text: string }>;
  wake: (() => void) | null;
}

/** How an agent's ACP command is found (tests point it at a stand-in agent). */
let resolveCommand: (agentId: string) => Promise<{ file: string; args: string[]; shell: boolean }> = acpCommand;
export function useAcpCommand(fn: typeof resolveCommand): void {
  resolveCommand = fn;
}

/** Live sessions, one per THE-VEL session and agent. */
const brains = new Map<string, Brain>();

function closeLater(key: string, brain: Brain): void {
  if (brain.idle !== null) clearTimeout(brain.idle);
  brain.idle = setTimeout(() => {
    brains.delete(key);
    void brain.client.close();
  }, IDLE_CLOSE_MS);
  brain.idle.unref();
}

/** Sessions started ahead of time, one per agent and folder, so a new chat's first step skips start-up. */
const spares = new Map<string, Promise<Brain | null>>();
let health: NodeJS.Timeout | null = null;

export async function closeAllBrains(): Promise<void> {
  if (health !== null) clearInterval(health);
  health = null;
  const all = [...brains.values(), ...(await Promise.all(spares.values())).filter((b): b is Brain => b !== null)];
  brains.clear();
  spares.clear();
  await Promise.all(all.map((b) => b.client.close().catch(() => undefined)));
}

/**
 * Called once THE-VEL has proved its agents at startup: a ready session for every agent that is
 * connected over ACP, kept ready (a health check every minute starts a new one if it died).
 */
export function keepAgentsReady(agentIds: string[], cwd: string): void {
  for (const agentId of agentIds) warmSpare(agentId, cwd);
  if (health !== null) clearInterval(health);
  health = setInterval(() => {
    for (const agentId of agentIds) {
      void spares.get(agentId + "|" + cwd)?.then((b) => {
        if (b === null || !b.client.alive) {
          spares.delete(agentId + "|" + cwd);
          warmSpare(agentId, cwd);
        }
      });
    }
    // A chat's session whose agent died is dropped; its next step opens a new one.
    for (const [key, b] of brains) if (!b.client.alive) brains.delete(key);
  }, 60_000);
  health.unref();
}

/** What is live now, for the Router panel. */
export function liveSessions(): Array<{ agentId: string; cwd: string; kind: "chat" | "ready" }> {
  return [...brains.entries()].map(([key, b]) => ({ agentId: key.split("|")[1] ?? "?", cwd: b.cwd, kind: "chat" as const }));
}

function warmSpare(agentId: string, cwd: string): void {
  const key = agentId + "|" + cwd;
  if (spares.has(key)) return;
  spares.set(key, openBrain(agentId, cwd).catch(() => null));
}

async function brainFor(key: string, agentId: string, cwd: string): Promise<{ brain: Brain; fresh: boolean }> {
  const known = brains.get(key);
  if (known !== undefined && known.client.alive && known.cwd === cwd) return { brain: known, fresh: false };
  if (known !== undefined) {
    brains.delete(key);
    void known.client.close();
  }
  // A ready session for this agent and folder is taken, and another is made ready behind it.
  const spareKey = agentId + "|" + cwd;
  const spare = spares.get(spareKey);
  let brain: Brain | null = null;
  if (spare !== undefined) {
    spares.delete(spareKey);
    brain = await spare;
    if (brain !== null && !brain.client.alive) brain = null;
    warmSpare(agentId, cwd);
  }
  brain ??= await openBrain(agentId, cwd);
  // Too many live sessions: the one unused longest is closed.
  if (brains.size >= MAX_LIVE) {
    const oldest = brains.keys().next().value;
    if (oldest !== undefined) {
      const b = brains.get(oldest);
      brains.delete(oldest);
      void b?.client.close();
    }
  }
  brains.set(key, brain);
  return { brain, fresh: true };
}

async function openBrain(agentId: string, cwd: string): Promise<Brain> {
  const brain: Brain = { client: null as unknown as AcpClient, cwd, sent: 0, model: null, idle: null, progress: [], wake: null };
  const push = (p: { kind: "thought" | "note"; text: string }) => {
    brain.progress.push(p);
    brain.wake?.();
  };
  brain.client = new AcpClient(
    await resolveCommand(agentId),
    cwd,
    "read",
    (p) => {
      if (p.kind === "thought") push({ kind: "thought", text: p.text });
      // The client reports each of the agent's own tool requests it answered; refusals are shown.
      else if (p.kind === "tool" && p.text.startsWith("Refused: ")) push({ kind: "note", text: "Refused " + p.text.slice(9) + " (THE-VEL runs every change itself)" });
    },
    // Reading and searching change nothing; everything else is THE-VEL's job.
    async (req) => SAFE_KINDS.has(req.kind),
  );
  await brain.client.start(agentEnv(agentId, cwd));
  // Plan mode, where the agent offers it: one more reason for it to answer instead of acting.
  await brain.client.setMode("plan");
  return brain;
}

/** The messages the agent hasn't seen yet, as text: THE-VEL's tool results and the user's new words. */
function newPart(messages: CanonicalMessage[], from: number): string {
  const lines: string[] = [];
  for (const m of messages.slice(from)) {
    for (const b of m.blocks) {
      if (b.kind === "text" && b.text.trim() !== "" && m.role === "user") lines.push("USER: " + b.text.trim());
      else if (b.kind === "tool_result") {
        const text = b.content.map((c) => (c.kind === "text" ? c.text : "[" + c.kind + "]")).join("\n");
        lines.push("RESULT (" + (b.isError ? "error" : "ok") + "): " + (text.length > 4_000 ? text.slice(0, 4_000) + "\n[cut]" : text));
      }
    }
  }
  return lines.join("\n\n") + "\n\nYour reply (commands for THE-VEL, or the final answer):";
}

/**
 * One step through the live session. `sessionKey` ties it to THE-VEL's session, so a new chat gets
 * a new agent session and a continued chat keeps its own.
 */
export async function* acpBrainStream(sessionKey: string, agentId: string, model: string | null, req: HarnessModelRequest, cwd: string, signal: AbortSignal): AsyncGenerator<ProviderEvent> {
  const key = sessionKey + "|" + agentId;
  let started = false;
  let brain: Brain;
  let fresh: boolean;
  try {
    ({ brain, fresh } = await brainFor(key, agentId, cwd));
  } catch (e) {
    yield { type: "error", error: { kind: "network", detail: "Could not start " + agentId + " over ACP: " + (e as Error).message } };
    return;
  }
  if (brain.idle !== null) clearTimeout(brain.idle);
  // A conversation that went back (compaction, /clear) or a first step: the whole picture again.
  const whole = fresh || brain.sent === 0 || brain.sent > req.messages.length;
  const text = whole ? textModePrompt(req) : newPart(req.messages, brain.sent);
  if (model !== null && model !== brain.model) {
    if (await brain.client.setModel(model)) brain.model = model;
  }
  yield { type: "answered-by", appId: agentId, modelId: brain.client.currentModelId ?? model, transport: "CLI-ACP", modelSource: brain.client.currentModelId !== null ? "reported" : "requested" };
  brain.progress = [];
  brain.client.takeOutput();
  let done = false;
  let failure: string | null = null;
  const prompt = brain.client.prompt(text, signal).then(
    (r) => {
      done = true;
      if (r.stopReason === "refusal") failure = "the agent refused the turn";
      brain.wake?.();
    },
    (e: unknown) => {
      done = true;
      failure = (e as Error).message;
      brain.wake?.();
    },
  );
  // Stream its thoughts and the refusals while it works.
  while (!done) {
    await new Promise<void>((resolve) => {
      brain.wake = resolve;
      setTimeout(resolve, 2_000);
    });
    brain.wake = null;
    for (const p of brain.progress.splice(0)) {
      started = true;
      yield { type: "thinking-delta", text: p.kind === "note" ? "\n" + p.text + "\n" : p.text };
    }
  }
  await prompt;
  for (const p of brain.progress.splice(0)) yield { type: "thinking-delta", text: p.kind === "note" ? "\n" + p.text + "\n" : p.text };
  void started;
  if (signal.aborted) return;
  if (failure !== null) {
    brains.delete(key);
    void brain.client.close();
    yield { type: "error", error: { kind: "network", detail: failure } };
    return;
  }
  brain.sent = req.messages.length;
  closeLater(key, brain);
  // The agent's own retry notices ("⚠ API error (attempt 1): …") are status, not its answer.
  const raw = brain.client.takeOutput();
  const notices = raw.split("\n").filter((l) => /^\s*⚠\s*API error/i.test(l));
  if (notices.length > 0) yield { type: "thinking-delta", text: "\n" + notices.join("\n") + "\n" };
  const reply = raw.split("\n").filter((l) => !/^\s*⚠\s*API error/i.test(l)).join("\n");
  const { text: said, calls } = parseStructured(reply) ?? parseReply(reply);
  if (said === "" && calls.length === 0) {
    yield { type: "error", error: { kind: "network", detail: "empty answer over ACP" } };
    return;
  }
  if (said !== "") yield { type: "text-delta", text: said };
  for (const call of calls) yield { type: "tool-call", id: "acp_" + crypto.randomUUID().slice(0, 12), name: call.name, argsDelta: JSON.stringify(call.args) };
  yield { type: "finish", reason: calls.length > 0 ? "tool_use" : "stop" };
}

/** Ends one live session (a connection probe's, once it has answered). */
export async function closeBrain(sessionKey: string, agentId: string): Promise<void> {
  const key = sessionKey + "|" + agentId;
  const brain = brains.get(key);
  brains.delete(key);
  if (brain?.idle != null) clearTimeout(brain.idle);
  await brain?.client.close().catch(() => undefined);
}
