/**
 * Hook runner (spec 4 / master §7.4): executes configured hooks out-of-process
 * with a JSON payload on stdin; exit 0 → parse stdout decision JSON; exit 2 →
 * hard block (stderr goes to the model); other codes → non-blocking warning.
 * PreToolUse chains `updatedInput` through each matching hook. Timeouts kill
 * the process tree and count as non-blocking no-decision.
 */
import { spawn } from "node:child_process";
import path from "node:path";
import os from "node:os";
import {
  HOOK_EVENTS,
  hookMatcherMatches,
  loadHookConfigs,
  parseHookStdout,
  type HookConfig,
  type HookEventName,
  type HookPayload,
  type HookRunResult,
} from "./events.js";

export interface HookRunContext {
  sessionId: string;
  cwd: string;
}

/** snake_case aliases are the documented field names existing hook scripts read. */
function stdinPayload(payload: HookPayload): Record<string, unknown> {
  return {
    ...payload,
    hook_event_name: payload.event,
    session_id: payload.sessionId,
    ...(payload.toolName !== undefined ? { tool_name: payload.toolName } : {}),
    ...(payload.output !== undefined ? { tool_response: payload.output } : {}),
  };
}

/** Asks the model to judge a prompt or agent hook; returns its reply. */
export type HookEvaluator = (request: { prompt: string; agent: boolean; model?: string; signal: AbortSignal }) => Promise<string>;

const HOOK_ANSWER = /\{[\s\S]*\}/;

/** Runs a prompt or agent hook. Only a clear {"ok": false} blocks; anything unclear doesn't. */
async function runPromptHook(hook: HookConfig, payload: HookPayload, evaluate: HookEvaluator | undefined): Promise<HookRunResult> {
  const started = Date.now();
  if (evaluate === undefined) return { status: "error", message: "no model available for this hook" };
  const event = JSON.stringify(stdinPayload(payload));
  const template = hook.prompt ?? "";
  const prompt = template.includes("$ARGUMENTS") ? template.split("$ARGUMENTS").join(event) : template + "\n\nEvent:\n" + event;
  try {
    const reply = await evaluate({
      prompt,
      agent: hook.agent === true,
      ...(hook.model !== undefined ? { model: hook.model } : {}),
      signal: AbortSignal.timeout(hook.timeout * 1000),
    });
    const parsed = JSON.parse(HOOK_ANSWER.exec(reply)?.[0] ?? "") as { ok?: unknown; reason?: unknown };
    if (parsed.ok === false) {
      return { status: "block", reason: typeof parsed.reason === "string" ? parsed.reason : "A hook's check did not pass", durationMs: Date.now() - started };
    }
    return { status: "ok", output: {}, durationMs: Date.now() - started };
  } catch (e) {
    return (e as Error).name === "TimeoutError"
      ? { status: "timeout", durationMs: Date.now() - started }
      : { status: "error", message: "prompt hook failed: " + (e as Error).message };
  }
}

/** Runs hooks and kills the whole process tree on timeout. */
export async function runHook(hook: HookConfig, payload: HookPayload, ctx: HookRunContext, evaluate?: HookEvaluator): Promise<HookRunResult> {
  const started = Date.now();
  if (hook.prompt !== undefined) return runPromptHook(hook, payload, evaluate);
  if (hook.url !== undefined) {
    try {
      const res = await fetch(hook.url, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify(stdinPayload(payload)),
        signal: AbortSignal.timeout(hook.timeout * 1000),
      });
      if (!res.ok) return { status: "error", message: "http hook returned " + res.status };
      return { status: "ok", output: parseHookStdout(await res.text()), durationMs: Date.now() - started };
    } catch (e) {
      return (e as Error).name === "TimeoutError"
        ? { status: "timeout", durationMs: Date.now() - started }
        : { status: "error", message: "http hook failed: " + (e as Error).message };
    }
  }
  const isWindows = os.platform() === "win32";
  const timeoutMs = hook.timeout * 1000;

  let child: ReturnType<typeof spawn>;
  try {
    child = spawn(hook.command, hook.args ?? [], {
      cwd: path.resolve(ctx.cwd),
      env: {
        ...(strippedEnv()),
        HARNESS_PROJECT_DIR: path.resolve(ctx.cwd),
        HARNESS_SESSION_ID: ctx.sessionId,
        CLAUDE_PROJECT_DIR: path.resolve(ctx.cwd),
        ...(hook.pluginRoot !== undefined ? { CLAUDE_PLUGIN_ROOT: hook.pluginRoot } : {}),
        ...(hook.env ?? {}),
      },
      windowsHide: true,
      // shell-line hooks, and .cmd/.bat shims, need a shell; plain binaries work either way
      shell: hook.shell === true || (isWindows && /\.(cmd|bat)$/i.test(hook.command)),
      stdio: ["pipe", "pipe", "pipe"],
    });
  } catch (e) {
    return { status: "error", message: (e as Error).message };
  }

  const stdinJson = JSON.stringify(stdinPayload(payload));
  let stdout = "";
  let stderr = "";
  child.stdout?.on("data", (c: Buffer) => (stdout += c.toString("utf-8")));
  child.stderr?.on("data", (c: Buffer) => (stderr += c.toString("utf-8")));
  child.stdin?.on("error", () => { /* EPIPE when the hook closes early */ });
  child.stdin?.write(stdinJson);
  child.stdin?.end();

  const killTree = () => {
    try {
      if (isWindows) {
        spawn("taskkill", ["/T", "/F", "/PID", String(child.pid ?? -1)], { windowsHide: true });
      } else if (child.pid !== undefined) {
        try {
          process.kill(-child.pid, "SIGKILL");
        } catch {
          child.kill("SIGKILL");
        }
      }
    } catch { /* already gone */ }
  };

  const code = await new Promise<number | null>((resolve) => {
    let done = false;
    const timer = setTimeout(() => {
      if (!done) {
        done = true;
        killTree();
        resolve(null); // timeout sentinel
      }
    }, timeoutMs);
    child.on("error", (err) => {
      if (!done) {
        done = true;
        clearTimeout(timer);
        resolve(Number.NaN); // spawn error sentinel
      }
      void err;
    });
    child.on("close", (c) => {
      if (!done) {
        done = true;
        clearTimeout(timer);
        resolve(c ?? -1);
      }
    });
  });

  const durationMs = Date.now() - started;
  if (Number.isNaN(code)) return { status: "error", message: "hook spawn failed (ENOENT?) " + stderr.trim() };
  if (code === null) return { status: "timeout", durationMs };

  if (code === 0) {
    return { status: "ok", output: parseHookStdout(stdout), durationMs };
  }
  if (code === 2) {
    return { status: "block", reason: stderr.trim() || "hook exit 2 (block)", durationMs };
  }
  return { status: "error", message: "hook exit " + String(code) + ": " + stderr.trim().slice(0, 500) };
}

/** Stripped env (spec 4 #7): no provider secrets/an tokens reach hook processes. */
function strippedEnv(): NodeJS.ProcessEnv {
  const env: NodeJS.ProcessEnv = {};
  for (const [k, v] of Object.entries(process.env)) {
    if (!/^HARNESS_|CALLER_|API_KEY|_TOKEN$|^ANTHROPIC|^OPENAI|^GEMINI|^ZAI_/i.test(k)) {
      env[k] = v;
    }
  }
  return env;
}

export interface HookRunnerOptions {
  configs: HookConfig[];
  sessionId: string;
  cwd: string;
}

/**
 * Lifecycle helper: run every hook matching an event, in config order.
 * `updatedInput` chains (each PreToolUse hook sees the latest input).
 */
export interface EventHookOutcome {
  blocked: boolean;
  reason?: string;
  updatedInput?: unknown;
  additionalContext: string[];
  /** PermissionRequest: the hook's answer, if it gave one */
  permission?: "allow" | "deny";
}

/** Events whose hooks may answer `decision: "block"` in their output. */
const BLOCKING_EVENTS = new Set<HookEventName>(["PreToolUse", "UserPromptSubmit", "Stop", "SubagentStop", "PermissionRequest"]);

export class HookRunner {
  private evaluate: HookEvaluator | undefined;

  constructor(private opts: HookRunnerOptions) {}

  /** Lets prompt and agent hooks ask the session's model. */
  setEvaluator(evaluate: HookEvaluator): void {
    this.evaluate = evaluate;
  }

  /** Swaps the active hooks, e.g. after the user trusts or un-trusts the folder. */
  setConfigs(configs: HookConfig[]): void {
    this.opts = { ...this.opts, configs };
  }

  /** Fire one event; tool events are filtered by matcher. */
  async fire(
    event: HookEventName,
    payload: Omit<HookPayload, "event" | "sessionId" | "cwd" | "timestamp">,
  ): Promise<EventHookOutcome> {
    const out: EventHookOutcome = { blocked: false, additionalContext: [] };
    let toolInput = payload.tool_input;
    for (const hook of this.opts.configs) {
      if (hook.event !== event) continue;
      if (hook.matcher !== undefined && payload.toolName !== undefined && !hookMatcherMatches(hook.matcher, payload.toolName)) continue;
      const res = await runHook(hook, {
        event,
        sessionId: this.opts.sessionId,
        cwd: this.opts.cwd,
        timestamp: new Date().toISOString(),
        ...payload,
        ...(toolInput !== undefined ? { tool_input: toolInput } : {}),
      }, { sessionId: this.opts.sessionId, cwd: this.opts.cwd }, this.evaluate);
      if (res.status === "block") {
        out.blocked = true;
        out.reason = res.reason;
        return out; // first explicit block wins
      }
      if (res.status === "ok" && res.output) {
        if (res.output.permission !== undefined && event === "PermissionRequest") out.permission = res.output.permission;
        if (event === "PreToolUse" && res.output.updatedInput !== undefined) {
          toolInput = res.output.updatedInput;
        }
        if (res.output.decision === "block" && BLOCKING_EVENTS.has(event)) {
          out.blocked = true;
          out.reason = res.output.reason ?? "hook decision block";
          return out;
        }
        if (res.output.additionalContext) out.additionalContext.push(res.output.additionalContext);
        if (res.output.reason && event !== "PreToolUse") out.reason = res.output.reason;
      }
      if (res.status === "timeout" || res.status === "error") {
        // non-blocking: recorded as additional context line for visibility
        out.additionalContext.push("[hook " + res.status + " on " + event + "]");
      }
      if (event === "PreToolUse") out.updatedInput = toolInput;
    }
    return out;
  }

  has(event: HookEventName): boolean {
    return this.opts.configs.some((c) => c.event === event);
  }
}

export { HOOK_EVENTS, loadHookConfigs };
