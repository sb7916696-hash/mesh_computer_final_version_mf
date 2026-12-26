/**
 * Agent Client Protocol (ACP) client: drives a coding agent that speaks ACP over stdio as a
 * live session, the way an editor does. THE-VEL is the client: it sends the task, streams the
 * agent's progress, answers its file reads and writes (inside the workspace only), and
 * answers its permission requests by the session's mode and the Reviewer gate.
 *
 * Protocol: newline-delimited JSON-RPC 2.0. Client → agent: initialize, session/new,
 * session/prompt, session/set_model, session/cancel. Agent → client: session/update
 * (notification), session/request_permission, fs/read_text_file, fs/write_text_file.
 * https://agentclientprotocol.com
 */
import { spawn, type ChildProcessWithoutNullStreams } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import readline from "node:readline";
import { killTree } from "@harness-studio/harness";
import type { AgentAccess } from "./agents.js";

export interface AcpModel {
  modelId: string;
  name: string;
}

export interface AcpProgress {
  kind: "message" | "thought" | "tool" | "plan";
  text: string;
}

/** Decides one permission request: true to allow. */
export type AcpPermissionCheck = (request: { title: string; kind: string; detail: string }) => Promise<boolean>;

export interface AcpRunResult {
  output: string;
  stopReason: string;
  models: AcpModel[];
  currentModelId: string | null;
  /** Files the agent wrote through THE-VEL. */
  written: string[];
}

interface Pending {
  resolve: (value: unknown) => void;
  reject: (error: Error) => void;
}

/** Tool kinds each access level may do without asking further. */
const ALLOWED: Record<AgentAccess, Set<string>> = {
  read: new Set(["read", "search", "think", "fetch"]),
  edit: new Set(["read", "search", "think", "fetch", "edit", "move"]),
  full: new Set(["read", "search", "think", "fetch", "edit", "move", "delete", "execute", "other"]),
};

function inside(root: string, file: string): string {
  const full = path.resolve(root, file);
  const rel = path.relative(root, full);
  if (rel.startsWith("..") || path.isAbsolute(rel)) throw new Error("Outside the workspace: " + file);
  return full;
}

export class AcpClient {
  private child: ChildProcessWithoutNullStreams | null = null;
  private nextId = 1;
  private readonly pending = new Map<number, Pending>();
  private sessionId: string | null = null;
  private output = "";
  private readonly written = new Set<string>();
  models: AcpModel[] = [];
  currentModelId: string | null = null;
  /** Set when the agent lists its models as a config option, which is then how they are switched. */
  private modelOption: string | null = null;

  constructor(
    private readonly command: { file: string; args: string[]; shell: boolean },
    private readonly cwd: string,
    private readonly access: AgentAccess,
    private onProgress: (p: AcpProgress) => void = () => undefined,
    private checkPermission: AcpPermissionCheck = async () => true,
  ) {}

  /** A session started ahead of time is handed to a run with that run's handlers. */
  useHandlers(onProgress: (p: AcpProgress) => void = () => undefined, checkPermission: AcpPermissionCheck = async () => true): void {
    this.onProgress = onProgress;
    this.checkPermission = checkPermission;
  }

  private send(message: Record<string, unknown>): void {
    if (process.env.THEVEL_ACP_LOG !== undefined) fs.appendFileSync(process.env.THEVEL_ACP_LOG, ">> " + JSON.stringify(message).slice(0, 600) + String.fromCharCode(10));
    this.child?.stdin.write(JSON.stringify({ jsonrpc: "2.0", ...message }) + "\n");
  }

  private request<T>(method: string, params: unknown, timeoutMs = 60_000): Promise<T> {
    const id = this.nextId++;
    return new Promise<T>((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(method + " timed out"));
      }, timeoutMs);
      this.pending.set(id, {
        resolve: (v) => {
          clearTimeout(timer);
          resolve(v as T);
        },
        reject: (e) => {
          clearTimeout(timer);
          reject(e);
        },
      });
      this.send({ id, method, params });
    });
  }

  async start(env: NodeJS.ProcessEnv): Promise<void> {
    const child = this.command.shell
      ? spawn([this.command.file, ...this.command.args].map((a) => (/\s/.test(a) ? '"' + a + '"' : a)).join(" "), { cwd: this.cwd, env, shell: process.env.ComSpec ?? true, windowsHide: true })
      : spawn(this.command.file, this.command.args, { cwd: this.cwd, env, windowsHide: true });
    this.child = child;
    child.stderr.on("data", () => undefined);
    child.on("exit", () => {
      for (const p of this.pending.values()) p.reject(new Error("The agent exited"));
      this.pending.clear();
    });
    readline.createInterface({ input: child.stdout }).on("line", (line) => void this.receive(line));
    await this.request("initialize", {
      protocolVersion: 1,
      clientCapabilities: { fs: { readTextFile: true, writeTextFile: this.access !== "read" }, terminal: false },
      clientInfo: { name: "the-vel", version: "0.1.0" },
    });
    const session = await this.request<{
      sessionId: string;
      models?: { availableModels?: Array<{ modelId: string; name?: string }>; currentModelId?: string };
      configOptions?: Array<{ id: string; category?: string; currentValue?: string; options?: Array<{ value: string; name?: string }> }>;
    }>("session/new", { cwd: this.cwd, mcpServers: [] }, 3 * 60_000);
    this.sessionId = session.sessionId;
    // Agents report their models in one of two ways: the older "models" field, or a "model" config option.
    const option = session.configOptions?.find((o) => o.category === "model" || o.id === "model");
    if (option !== undefined) {
      this.modelOption = option.id;
      this.models = (option.options ?? []).map((o) => ({ modelId: o.value, name: o.name ?? o.value }));
      this.currentModelId = option.currentValue ?? null;
    } else {
      this.models = (session.models?.availableModels ?? []).map((m) => ({ modelId: m.modelId, name: m.name ?? m.modelId }));
      this.currentModelId = session.models?.currentModelId ?? null;
    }
  }

  /** Switches the agent's own model, when it offers that. */
  async setModel(modelId: string): Promise<boolean> {
    if (this.sessionId === null || !this.models.some((m) => m.modelId === modelId) || modelId === this.currentModelId) return false;
    try {
      if (this.modelOption !== null) await this.request("session/set_config_option", { sessionId: this.sessionId, configId: this.modelOption, value: modelId });
      else await this.request("session/set_model", { sessionId: this.sessionId, modelId });
      this.currentModelId = modelId;
      return true;
    } catch {
      return false;
    }
  }

  async prompt(text: string, signal: AbortSignal, timeoutMs = 45 * 60_000): Promise<{ stopReason: string }> {
    if (this.sessionId === null) throw new Error("No ACP session");
    const onAbort = (): void => {
      if (this.sessionId !== null) this.send({ method: "session/cancel", params: { sessionId: this.sessionId } });
    };
    signal.addEventListener("abort", onAbort, { once: true });
    try {
      return await this.request<{ stopReason: string }>("session/prompt", { sessionId: this.sessionId, prompt: [{ type: "text", text }] }, timeoutMs);
    } finally {
      signal.removeEventListener("abort", onAbort);
    }
  }

  /** What the agent said since the last call, then forgotten: one prompt's answer in a long session. */
  takeOutput(): string {
    const out = this.output;
    this.output = "";
    return out;
  }

  /** Switches the agent's mode (e.g. "plan"), when it offers that. */
  async setMode(modeId: string): Promise<boolean> {
    if (this.sessionId === null) return false;
    try {
      await this.request("session/set_mode", { sessionId: this.sessionId, modeId });
      return true;
    } catch {
      return false;
    }
  }

  get alive(): boolean {
    return this.child !== null && this.child.exitCode === null;
  }

  result(stopReason: string): AcpRunResult {
    return { output: this.output.trim(), stopReason, models: this.models, currentModelId: this.currentModelId, written: [...this.written] };
  }

  /** Ends the agent and waits until it has gone, so it never outlives its task. */
  async close(): Promise<void> {
    const child = this.child;
    this.child = null;
    if (child === null || child.exitCode !== null || child.pid === undefined) return;
    const gone = new Promise<void>((resolve) => child.once("exit", () => resolve()));
    child.stdin.end();
    await killTree(child.pid);
    await Promise.race([gone, new Promise((r) => setTimeout(r, 5_000))]);
  }

  private async receive(line: string): Promise<void> {
    if (process.env.THEVEL_ACP_LOG !== undefined) fs.appendFileSync(process.env.THEVEL_ACP_LOG, line.slice(0, 2000) + "\n");
    let message: { id?: number; method?: string; params?: Record<string, unknown>; result?: unknown; error?: { message?: string } };
    try {
      message = JSON.parse(line) as typeof message;
    } catch {
      return;
    }
    if (message.method === undefined && message.id !== undefined) {
      const pending = this.pending.get(message.id);
      if (pending === undefined) return;
      this.pending.delete(message.id);
      if (message.error !== undefined) pending.reject(new Error(message.error.message ?? "ACP error"));
      else pending.resolve(message.result);
      return;
    }
    if (message.method === "session/update") {
      this.update((message.params?.update ?? {}) as Record<string, unknown>);
      return;
    }
    if (message.id === undefined) return;
    const reply = (result: unknown): void => this.send({ id: message.id, result });
    const fail = (why: string): void => this.send({ id: message.id, error: { code: -32000, message: why } });
    const params = message.params ?? {};
    try {
      if (message.method === "fs/read_text_file") {
        const text = fs.readFileSync(inside(this.cwd, String(params.path)), "utf-8");
        const lines = text.split("\n");
        const start = typeof params.line === "number" ? Math.max(0, params.line - 1) : 0;
        const end = typeof params.limit === "number" ? start + params.limit : lines.length;
        reply({ content: lines.slice(start, end).join("\n") });
      } else if (message.method === "fs/write_text_file") {
        if (this.access === "read") return fail("This session only allows reading.");
        const file = inside(this.cwd, String(params.path));
        fs.mkdirSync(path.dirname(file), { recursive: true });
        fs.writeFileSync(file, String(params.content), "utf-8");
        this.written.add(path.relative(this.cwd, file).replace(/\\/g, "/"));
        reply(null);
      } else if (message.method === "session/request_permission") {
        const toolCall = (params.toolCall ?? {}) as { title?: string; kind?: string; rawInput?: unknown };
        const options = (params.options ?? []) as Array<{ optionId: string; kind: string }>;
        const kind = toolCall.kind ?? "other";
        const allowed = ALLOWED[this.access].has(kind) && (await this.checkPermission({ title: toolCall.title ?? kind, kind, detail: JSON.stringify(toolCall.rawInput ?? {}).slice(0, 2000) }));
        const choice = options.find((o) => o.kind === (allowed ? "allow_once" : "reject_once")) ?? options.find((o) => o.kind.startsWith(allowed ? "allow" : "reject"));
        this.onProgress({ kind: "tool", text: (allowed ? "Allowed: " : "Refused: ") + (toolCall.title ?? kind) });
        reply(choice === undefined ? { outcome: { outcome: "cancelled" } } : { outcome: { outcome: "selected", optionId: choice.optionId } });
      } else {
        fail("Not supported: " + String(message.method));
      }
    } catch (e) {
      fail((e as Error).message);
    }
  }

  private update(update: Record<string, unknown>): void {
    const kind = update.sessionUpdate;
    const content = update.content as { type?: string; text?: string } | undefined;
    if (kind === "agent_message_chunk" && content?.type === "text") {
      this.output += content.text ?? "";
      this.onProgress({ kind: "message", text: content.text ?? "" });
    } else if (kind === "agent_thought_chunk" && content?.type === "text") {
      this.onProgress({ kind: "thought", text: content.text ?? "" });
    } else if (kind === "tool_call" && typeof update.title === "string") {
      this.onProgress({ kind: "tool", text: update.title });
    } else if (kind === "plan" && Array.isArray(update.entries)) {
      this.onProgress({ kind: "plan", text: (update.entries as Array<{ content?: string }>).map((e) => e.content ?? "").join("; ") });
    } else if (kind === "current_model_update" || kind === "model_update") {
      const id = (update.modelId ?? update.currentModelId) as string | undefined;
      if (id !== undefined) this.currentModelId = id;
    }
  }
}

/** One task, start to finish, in a fresh session. */
/**
 * Sessions started ahead of time, one per agent, folder and access level. Starting one can
 * take minutes (an agent connects its own MCP servers first), so THE-VEL does it at startup and
 * again after each run, and a prompt finds one ready.
 */
const warm = new Map<string, Promise<AcpClient | null>>();
const warmKey = (command: { file: string; args: string[] }, cwd: string, access: AgentAccess) => [command.file, ...command.args, cwd, access].join("|");

export function prewarmAcp(command: { file: string; args: string[]; shell: boolean }, cwd: string, access: AgentAccess, env: NodeJS.ProcessEnv): Promise<boolean> {
  const key = warmKey(command, cwd, access);
  if (!warm.has(key)) {
    const client = new AcpClient(command, cwd, access);
    warm.set(key, client.start(env).then(() => client, async () => {
      await client.close().catch(() => undefined);
      warm.delete(key);
      return null;
    }));
  }
  return warm.get(key)!.then((c) => c !== null);
}

async function takeWarm(command: { file: string; args: string[] }, cwd: string, access: AgentAccess): Promise<AcpClient | null> {
  const key = warmKey(command, cwd, access);
  const pending = warm.get(key);
  if (pending === undefined) return null;
  warm.delete(key);
  return pending;
}

/** Closes every warm session (on shutdown). */
export async function closeWarmAcp(): Promise<void> {
  const all = [...warm.values()];
  warm.clear();
  await Promise.all(all.map(async (p) => (await p)?.close().catch(() => undefined)));
}

export async function runAcpAgent(opts: {
  command: { file: string; args: string[]; shell: boolean };
  cwd: string;
  task: string;
  access: AgentAccess;
  modelId?: string;
  signal: AbortSignal;
  onProgress?: (p: AcpProgress) => void;
  checkPermission?: AcpPermissionCheck;
  env: NodeJS.ProcessEnv;
}): Promise<AcpRunResult> {
  const ready = await takeWarm(opts.command, opts.cwd, opts.access);
  const client = ready ?? new AcpClient(opts.command, opts.cwd, opts.access, opts.onProgress, opts.checkPermission);
  if (ready !== null) client.useHandlers(opts.onProgress, opts.checkPermission);
  // The next run gets a session that is already started.
  prewarmAcp(opts.command, opts.cwd, opts.access, opts.env);
  try {
    if (ready === null) await client.start(opts.env);
    if (opts.modelId !== undefined && opts.modelId !== "default") await client.setModel(opts.modelId);
    const { stopReason } = await client.prompt(opts.task, opts.signal);
    return client.result(stopReason);
  } finally {
    await client.close();
  }
}

/** The models an ACP agent offers, from a session that is started and closed again. */
export async function listAcpModels(command: { file: string; args: string[]; shell: boolean }, cwd: string, env: NodeJS.ProcessEnv): Promise<{ models: AcpModel[]; currentModelId: string | null }> {
  const client = new AcpClient(command, cwd, "read");
  try {
    await client.start(env);
    return { models: client.models, currentModelId: client.currentModelId };
  } finally {
    await client.close();
  }
}
