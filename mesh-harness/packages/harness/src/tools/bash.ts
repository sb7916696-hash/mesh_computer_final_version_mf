/**
 * Bash tool: spawn a shell command with per-tool timeout (default 120s, max
 * 600s), abort-signaled process-tree kill, and stdout+stderr capture. A command
 * that reaches its timeout moves to the background instead of being stopped, and
 * the user can move a running one there too.
 */
import { spawn } from "node:child_process";
import type { ChildProcessWithoutNullStreams } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { z } from "zod";
import { isWindows } from "../platform.js";
import { resolveShell } from "../shell.js";
import { composeSignals, killTree } from "../loop/cancellation.js";
import { sanitizeChildEnv } from "../env.js";
import { backgroundTasksDisabled, registerBackgroundShell } from "./background-shells.js";
import { defineTool, errorOut, textOut } from "./registry.js";
import type { ToolOut } from "./registry.js";

const params = z.object({
  command: z.string().min(1),
  /** Optional cwd INSIDE the workspace. */
  cwd: z.string().optional(),
  timeout: z.number().int().min(1).max(600_000).optional(),
  description: z.string().max(200).optional(),
  /** Return immediately; follow it with BashOutput, stop it with KillShell. */
  run_in_background: z.boolean().optional(),
});

const DEFAULT_TIMEOUT = 120_000;
const CAPTURE_CAP = 200_000;

function cap(s: string): string {
  return s.length > CAPTURE_CAP ? s.slice(s.length - CAPTURE_CAP) : s;
}

/** All it does is wait, so reaching its timeout means it overran, not that it's still working. */
const ONLY_WAITS = /^\s*(sleep|start-sleep)(\s|$)/i;
const CHANGES_FOLDER = /(^|[\s;&|(])(cd|pushd|popd|chdir)(?=[\s;&|)]|$)/;

export const bashTool = defineTool({
  name: "Bash",
  description:
    "Run a shell command. It always starts in the workspace folder, and a cd does not carry over to the next call. " +
    resolveShell().guidance + " " +
    "stdout+stderr are captured; pass timeout in ms (max 600000). A command that reaches its timeout " +
    "moves to the background and keeps running, unless it starts with sleep; the result says so, and you " +
    "follow it with BashOutput and KillShell. On external abort the whole process tree is killed. Set " +
    "run_in_background for anything that keeps running, such as dev servers.",
  isReadOnly: false,
  parameters: params,
  async execute(args, ctx): Promise<ToolOut> {
    const a = params.parse(args) as { command: string; cwd?: string; timeout?: number; description?: string; run_in_background?: boolean };
    const timeout = Math.min(a.timeout ?? DEFAULT_TIMEOUT, 600_000);
    const cwd = a.cwd ? path.resolve(ctx.workspaceRoot, a.cwd) : path.resolve(ctx.workspaceRoot);
    const relative = path.relative(path.resolve(ctx.workspaceRoot), cwd);
    if (relative.startsWith("..") || path.isAbsolute(relative)) {
      return errorOut("cwd escapes the workspace root: " + a.cwd);
    }
    if (!fs.existsSync(cwd)) return errorOut("cwd does not exist: " + cwd + ". Create it first.");
    const canMove = !backgroundTasksDisabled();
    if (a.run_in_background === true && !canMove) return errorOut("Background commands are turned off (THEVEL_DISABLE_BACKGROUND_TASKS).");

    const movesAtTimeout = canMove && !ONLY_WAITS.test(a.command);
    const { signal, timeoutHit, dispose } = composeSignals(ctx.signal, movesAtTimeout ? undefined : timeout);
    // Spec 15 §S4: never inherit provider keys / tokens / vault passphrases.
    const shell = resolveShell();
    const env = {
      ...sanitizeChildEnv({
        allow: Array.isArray(ctx.extra?.envWhitelist) ? (ctx.extra.envWhitelist as string[]) : [],
      }),
      ...shell.env,
      GIT_PAGER: "cat",
      NO_COLOR: "1",
    };
    let child: ChildProcessWithoutNullStreams;
    try {
      if (isWindows()) {
        child = spawn(shell.file, shell.args(a.command), {
          cwd,
          env,
          windowsHide: true,
          // cmd tokenizes the line itself; Node's default quoting mangles
          // embedded quotes (`node -p "2+3"` executed as the string "2+3")
          windowsVerbatimArguments: shell.verbatim,
        });
      } else {
        child = spawn("/bin/sh", ["-c", a.command], {
          cwd,
          env,
          detached: true, // own pgroup => tree kill via process.kill(-pid)
          windowsHide: true,
        });
      }
    } catch (e) {
      dispose();
      return errorOut("Bash spawn failed: " + (e as Error).message);
    }

    if (a.run_in_background === true) {
      dispose();
      const id = registerBackgroundShell(child, a.command);
      // A subagent's background commands end with its run.
      if (ctx.processes?.endsMovedCommands === true && child.pid !== undefined) {
        const started = child.pid;
        ctx.processes.track(started);
        child.once("close", () => ctx.processes?.untrack(started));
      }
      return textOut("Started in the background as " + id + ". Use BashOutput to read its output and KillShell to stop it.");
    }

    const pid = child.pid ?? -1;
    ctx.processes?.track(pid);
    let stdout = "";
    let stderr = "";
    const onStdout = (c: Buffer): void => {
      stdout = cap(stdout + c.toString("utf-8"));
    };
    const onStderr = (c: Buffer): void => {
      stderr = cap(stderr + c.toString("utf-8"));
    };
    child.stdout.on("data", onStdout);
    child.stderr.on("data", onStderr);
    const abortFn = () => {
      // A process that survived could hold these open, and "close" would wait for it.
      void killTree(pid).finally(() => {
        child.stdout.destroy();
        child.stderr.destroy();
      });
    };
    signal.addEventListener("abort", abortFn, { once: true });

    let moveTimer: NodeJS.Timeout | undefined;
    let withdrawOffer = (): void => undefined;
    const ending = await new Promise<{ code: number | null } | { movedBy: "timeout" | "user" }>((resolve) => {
      child.on("error", (err: NodeJS.ErrnoException) => {
        stderr += "\n" + String(err.message ?? err);
        resolve({ code: -1 });
      });
      child.on("close", (exitCode: number | null) => resolve({ code: exitCode }));
      // Already being stopped: moving it now would report as running something that's dying.
      const move = (movedBy: "timeout" | "user"): void => {
        if (!signal.aborted) resolve({ movedBy });
      };
      if (movesAtTimeout) moveTimer = setTimeout(() => move("timeout"), timeout);
      if (canMove) withdrawOffer = ctx.processes?.offerMove(() => move("user")) ?? withdrawOffer;
      if (canMove && ctx.processes?.moveNewCommands === true) move("user");
    });

    clearTimeout(moveTimer);
    withdrawOffer();
    dispose();
    signal.removeEventListener("abort", abortFn);

    if ("movedBy" in ending) {
      child.stdout.off("data", onStdout);
      child.stderr.off("data", onStderr);
      if (ctx.processes?.endsMovedCommands === true) child.once("close", () => ctx.processes?.untrack(pid));
      else ctx.processes?.untrack(pid);
      const earlier = stdout === "" && stderr === "" ? "" : collect(stdout, stderr);
      const id = registerBackgroundShell(child, a.command, earlier);
      return textOut(
        (ending.movedBy === "timeout"
          ? "Command did not complete within its " + Math.ceil(timeout / 1000) + "s timeout and was moved to the background as " + id + "."
          : "The user moved this command to the background as " + id + ".") +
          " Use BashOutput to read its output and KillShell to stop it." +
          (CHANGES_FOLDER.test(a.command) ? "\nSession cwd remains " + cwd + "; directory changes made by the backgrounded command do not apply to subsequent commands." : "") +
          (earlier === "" ? "" : "\nOutput so far:\n" + earlier),
      );
    }

    const code = ending.code;
    ctx.processes?.untrack(pid);

    const timedOut = timeoutHit();
    if (timedOut) {
      return errorOut("Bash timed out after " + timeout + " ms (process tree killed).\n" + collect(stdout, stderr));
    }
    if (ctx.signal.aborted) {
      return errorOut("Bash cancelled by abort signal (process tree killed)." + (stdout || stderr ? "\n" + collect(stdout, stderr) : ""));
    }
    const body = collect(stdout, stderr);
    if (code === 0) return textOut(body);
    return textOut(body + "\n(exit code: " + String(code === null ? "killed" : code) + ")", code !== 0);
  },
});

function collect(stdout: string, stderr: string): string {
  let out = stdout;
  if (stderr) out += (out ? "\n" : "") + "--- stderr ---\n" + stderr;
  return out.trim() === "" ? "(no output)" : out.trimEnd();
}
