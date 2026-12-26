/**
 * Reverse MCP bridge: desktop apps such as Claude Desktop and Antigravity run THE-VEL as an
 * MCP server (see `mcp-bridge.ts`) and pull work from it. Nothing here drives an app: the
 * app's own model asks for the next task when the user tells it to, does it with whatever
 * model and thinking level the user picked in the app, and hands the result back.
 *
 * A task is a subagent's whole job, given to an app whose role is set to provider
 * "desktop". Its result becomes the subagent's report, as if a model had run it here.
 */
import crypto from "node:crypto";

export interface BridgeTask {
  id: string;
  appId: string;
  role: string;
  prompt: string;
  /** What the app needs to know: workspace, project stack, the Brain's notes. */
  context: string;
  createdAt: number;
  status: "waiting" | "taken" | "done" | "limit_reached" | "cancelled";
  output?: string;
}

export interface PeerMessage {
  at: number;
  from: string;
  to: string;
  content: string;
}

export interface ReportedModels {
  subModels: string[];
  thinkingLevels: string[];
  at: number;
}

const MAX_MESSAGES = 200;

interface Waiter {
  resolve: (result: { output: string; limitReached: boolean; subModel?: string; thinking?: string }) => void;
}

export class BridgeHub {
  private readonly tasks: BridgeTask[] = [];
  private readonly waiters = new Map<string, Waiter>();
  private readonly pollers = new Map<string, Array<() => void>>();
  readonly messages: PeerMessage[] = [];
  readonly reported = new Map<string, ReportedModels>();
  /** When each app last asked for work, so the UI can say whether it is connected. */
  readonly lastSeen = new Map<string, number>();

  private key(appId: string): string {
    return appId.trim().toLowerCase();
  }

  /** Queues a task for an app and waits for its result, or for the run to stop. */
  run(appId: string, role: string, prompt: string, context: string, signal: AbortSignal): Promise<{ output: string; limitReached: boolean; subModel?: string; thinking?: string } | null> {
    const task: BridgeTask = { id: "task_" + crypto.randomUUID().replace(/-/g, "").slice(0, 12), appId: this.key(appId), role, prompt, context, createdAt: Date.now(), status: "waiting" };
    this.tasks.push(task);
    this.wake(task.appId);
    return new Promise((resolve) => {
      const onAbort = (): void => {
        task.status = "cancelled";
        this.waiters.delete(task.id);
        resolve(null);
      };
      if (signal.aborted) return onAbort();
      signal.addEventListener("abort", onAbort, { once: true });
      this.waiters.set(task.id, {
        resolve: (result) => {
          signal.removeEventListener("abort", onAbort);
          resolve(result);
        },
      });
    });
  }

  /** The app's next task, waiting up to `waitMs` for one to arrive. */
  async next(appId: string, waitMs: number): Promise<{ task: BridgeTask; messages: PeerMessage[] } | { task: null; messages: PeerMessage[] }> {
    const app = this.key(appId);
    this.lastSeen.set(app, Date.now());
    const take = (): BridgeTask | undefined => {
      const task = this.tasks.find((t) => t.appId === app && t.status === "waiting");
      if (task !== undefined) task.status = "taken";
      return task;
    };
    let task = take();
    if (task === undefined && waitMs > 0) {
      await new Promise<void>((resolve) => {
        const timer = setTimeout(done, waitMs);
        const list = this.pollers.get(app) ?? [];
        function done(): void {
          clearTimeout(timer);
          resolve();
        }
        list.push(done);
        this.pollers.set(app, list);
      });
      task = take();
    }
    const messages = this.messages.filter((m) => this.key(m.to) === app || m.to === "*");
    return task === undefined ? { task: null, messages } : { task, messages };
  }

  submit(appId: string, taskId: string | undefined, output: string, limitReached: boolean, subModel?: string, thinking?: string): BridgeTask | null {
    const app = this.key(appId);
    const task = taskId !== undefined
      ? this.tasks.find((t) => t.id === taskId)
      : [...this.tasks].reverse().find((t) => t.appId === app && t.status === "taken");
    if (task === undefined || (task.status !== "taken" && task.status !== "waiting")) return null;
    task.status = limitReached ? "limit_reached" : "done";
    task.output = output;
    this.waiters.get(task.id)?.resolve({ output, limitReached, ...(subModel !== undefined ? { subModel } : {}), ...(thinking !== undefined ? { thinking } : {}) });
    this.waiters.delete(task.id);
    return task;
  }

  message(from: string, to: string, content: string): PeerMessage {
    const message = { at: Date.now(), from, to, content: content.slice(0, 8000) };
    this.messages.push(message);
    if (this.messages.length > MAX_MESSAGES) this.messages.splice(0, this.messages.length - MAX_MESSAGES);
    this.wake(this.key(to));
    return message;
  }

  register(appId: string, subModels: string[], thinkingLevels: string[]): void {
    this.reported.set(this.key(appId), { subModels: subModels.slice(0, 20), thinkingLevels: thinkingLevels.slice(0, 10), at: Date.now() });
    this.lastSeen.set(this.key(appId), Date.now());
  }

  pending(): BridgeTask[] {
    return this.tasks.filter((t) => t.status === "waiting" || t.status === "taken");
  }

  private wake(app: string): void {
    for (const done of this.pollers.get(app) ?? []) done();
    this.pollers.delete(app);
  }
}
