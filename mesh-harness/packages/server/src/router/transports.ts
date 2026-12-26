/**
 * The ways a CLI agent can be reached, best first:
 *
 * - ACP: a live session over stdin/stdout (Agent Client Protocol). Streams its messages,
 *   thoughts and tool calls, and takes a chosen model. OpenCode, Gemini CLI, Goose…
 * - Headless: one prompt in, the answer out (`-p` / `exec` / `run`). agy, Codex, Claude Code…
 * - MCP worker: the agent is open and pulls tasks from THE-VEL's MCP server, for agents with
 *   neither of the above (Freebuff).
 *
 * Each yields the same stream of chunks, so the router treats them alike.
 */
import { spawn } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { killTree } from "@harness-studio/harness";
import { runAcpAgent } from "../acp.js";
import { acpCommand, agentEnv, agentFile, CLI_AGENTS, findCliAgents, unwrapShim, type AgentAccess, type FoundCliAgent } from "../agents.js";

export type Transport = "acp" | "headless" | "worker";

export type Chunk =
  | { type: "text"; text: string }
  | { type: "note"; text: string }
  | { type: "exit"; code: number | null; stderr: string };

export interface RunRequest {
  agentId: string;
  /** null: the model the agent's own settings pick. */
  model: string | null;
  task: string;
  cwd: string;
  access: AgentAccess;
  signal: AbortSignal;
  /**
   * A command line THE-VEL worked out for this agent itself (connect.ts), used instead of the
   * agent's default one: `{prompt}`, `{schema}` and `{schemaJson}` are filled in here. `inline`
   * passes the task itself rather than a pointer to a file with it; only for a program started
   * without a shell.
   */
  way?: { args: string[]; inline: boolean };
  /** The reply shape: a file holding it (`{schema}`) and the JSON itself (`{schemaJson}`). */
  schema?: { file: string; json: string };
}

export type Runner = (req: RunRequest) => AsyncGenerator<Chunk>;

const ANSI = /\u001b\[[0-9;?]*[A-Za-z]|\u001b\][^\u0007]*\u0007/g;

let agentsCache: { at: number; agents: FoundCliAgent[] } | null = null;
/** The CLI agents installed here and which ways in each has (cached for a minute). */
export async function installedAgents(): Promise<FoundCliAgent[]> {
  if (agentsCache === null || Date.now() - agentsCache.at > 60_000) agentsCache = { at: Date.now(), agents: await findCliAgents() };
  return agentsCache.agents;
}

/** The ways in an agent has, best first. */
export function waysFor(agent: FoundCliAgent | undefined, workerConnected: boolean): Transport[] {
  const ways: Transport[] = [];
  if (agent?.acp === true) ways.push("acp");
  if (agent !== undefined && agent.ready && CLI_AGENTS.find((d) => d.id === agent.id)?.acpOnly !== true) ways.push("headless");
  if (workerConnected) ways.push("worker");
  return ways;
}

/** Writes the task to a file the agent is told to read, so nothing from it passes through a shell. */
function taskFileFor(cwd: string, task: string): { file: string; relative: string } {
  const dir = path.join(cwd, ".harness", "tasks");
  fs.mkdirSync(dir, { recursive: true });
  const file = path.join(dir, "task-" + Date.now().toString(36) + Math.random().toString(36).slice(2, 6) + ".md");
  fs.writeFileSync(file, task, "utf-8");
  return { file, relative: path.relative(cwd, file).replace(/\\/g, "/") };
}

const POINTER = (relative: string) => "Do the task described in the file " + relative + " in this folder. Read that file first. Then reply to the user directly with the result";

/** A queue that turns child-process callbacks into an async stream. */
function channel<T>() {
  const items: T[] = [];
  let wake: (() => void) | null = null;
  let closed = false;
  return {
    push(item: T) {
      items.push(item);
      wake?.();
    },
    close() {
      closed = true;
      wake?.();
    },
    async *drain(): AsyncGenerator<T> {
      while (true) {
        while (items.length > 0) yield items.shift()!;
        if (closed) return;
        await new Promise<void>((r) => (wake = r));
        wake = null;
      }
    },
  };
}

/** Headless: one prompt, the agent's printed answer streamed back as it comes. */
export const runHeadless: Runner = async function* ({ agentId, model, task, cwd, access, signal, way, schema }) {
  const def = CLI_AGENTS.find((d) => d.id === agentId);
  if (def === undefined) throw new Error("Unknown agent " + agentId);
  const file = await agentFile(def);
  if (file === null) throw new Error(def.name + " isn't installed");
  // An npm wrapper is started as the program it wraps, so no cmd reads the arguments.
  const unwrapped = unwrapShim(file);
  const shell = unwrapped === null && /\.(cmd|bat)$/i.test(file);
  // Windows caps a command line at 32k characters; a longer task goes in the file.
  const direct = way?.inline === true && !shell && task.length <= 28_000;
  const { file: taskFile, relative } = taskFileFor(cwd, direct ? "" : task);
  const prompt = direct ? task : POINTER(relative);
  const fill = (a: string) => (a === "{prompt}" ? prompt : a === "{schema}" ? (schema?.file ?? "") : a === "{schemaJson}" ? (schema?.json ?? "") : a);
  const own = way !== undefined ? way.args.map(fill) : def.args(prompt, access, "");
  const args = [...own, ...(model !== null && def.modelArgs !== undefined ? def.modelArgs(model) : []), ...(def.dirArgs?.(cwd) ?? [])];
  // Through cmd, quotes and the like would be read as shell syntax; spawned directly they are not.
  if ((shell || !direct) && args.some((a) => /["%&|<>^]/.test(a))) throw new Error("Refusing to pass shell characters to " + def.name);
  const q = (a: string) => (/\s/.test(a) ? '"' + a + '"' : a);
  const child = shell
    ? spawn([file, ...args].map(q).join(" "), { cwd, env: agentEnv(agentId, cwd), windowsHide: true, shell: process.env.ComSpec ?? "cmd.exe", stdio: ["ignore", "pipe", "pipe"] })
    : spawn(unwrapped?.command ?? file, [...(unwrapped?.prefix ?? []), ...args], { cwd, env: agentEnv(agentId, cwd), windowsHide: true, stdio: ["ignore", "pipe", "pipe"] });
  const stop = () => {
    if (child.pid !== undefined) void killTree(child.pid).catch(() => child.kill());
  };
  signal.addEventListener("abort", stop, { once: true });
  const out = channel<Chunk>();
  let stderr = "";
  let finished = false;
  child.stdout?.on("data", (d: Buffer) => out.push({ type: "text", text: d.toString().replace(ANSI, "") }));
  child.stderr?.on("data", (d: Buffer) => {
    stderr = (stderr + d.toString().replace(ANSI, "")).slice(-20_000);
  });
  child.on("error", (e) => {
    stderr += e.message;
  });
  child.on("close", (code) => {
    finished = true;
    out.push({ type: "exit", code, stderr });
    out.close();
  });
  try {
    yield* out.drain();
  } finally {
    signal.removeEventListener("abort", stop);
    if (!finished) stop();
    try {
      fs.rmSync(taskFile, { force: true });
    } catch { /* left for the OS */ }
  }
};

/** ACP: a live session on the chosen model; what it says and does streams back. */
export const runAcp: Runner = async function* ({ agentId, model, task, cwd, access, signal }) {
  const command = await acpCommand(agentId);
  const out = channel<Chunk>();
  let answer = "";
  const done = runAcpAgent({
    command,
    cwd,
    task,
    access,
    ...(model !== null ? { modelId: model } : {}),
    signal,
    env: agentEnv(agentId, cwd),
    onProgress: (p) => {
      if (p.kind === "message") {
        answer += p.text;
        out.push({ type: "text", text: p.text });
      } else if (p.kind === "tool" || p.kind === "plan") out.push({ type: "note", text: p.text });
    },
  }).then(
    (result) => {
      // Text that came only in the final result, not as it went.
      if (result.output.trim() !== "" && answer.trim() === "") out.push({ type: "text", text: result.output });
      out.push({ type: "exit", code: result.stopReason === "refusal" || result.stopReason === "error" ? 1 : 0, stderr: result.stopReason === "end_turn" ? "" : "stop reason: " + result.stopReason });
      out.close();
    },
    (e: unknown) => {
      out.push({ type: "exit", code: 1, stderr: (e as Error).message });
      out.close();
    },
  );
  yield* out.drain();
  await done;
};

/** MCP worker: the task goes on THE-VEL's queue and the open agent picks it up. */
export function workerRunner(run: (agentId: string, task: string, signal: AbortSignal) => Promise<{ output: string; limitReached: boolean } | null>): Runner {
  return async function* ({ agentId, task, signal }) {
    yield { type: "note", text: "Waiting for " + agentId + " to pick up the task over MCP…" };
    const result = await run(agentId, task, signal);
    if (result === null) {
      yield { type: "exit", code: 1, stderr: signal.aborted ? "stopped" : "no answer" };
      return;
    }
    if (result.output !== "") yield { type: "text", text: result.output };
    yield { type: "exit", code: result.limitReached ? 1 : 0, stderr: result.limitReached ? "the worker reported a usage limit" : "" };
  };
}
