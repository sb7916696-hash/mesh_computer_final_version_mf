/**
 * Background shells: `Bash` with run_in_background returns at once and the agent
 * follows the command with BashOutput and stops it with KillShell. A foreground
 * command also lands here when it reaches its timeout or the user moves it. These
 * outlive a turn on purpose (dev servers, watchers), so they end with the process
 * rather than the turn.
 */
import type { ChildProcessWithoutNullStreams } from "node:child_process";
import crypto from "node:crypto";
import { z } from "zod";
import { killTree } from "../loop/cancellation.js";
import { defineTool, errorOut, textOut } from "./registry.js";

const MAX_OUTPUT = 400_000;

interface BackgroundShell {
  id: string;
  command: string;
  pid: number;
  output: string;
  /** characters of `output` already returned to the agent */
  readOffset: number;
  /** characters dropped from the front when the buffer was trimmed */
  dropped: number;
  exitCode: number | null;
  done: boolean;
  enteredAt: number;
}

const shells = new Map<string, BackgroundShell>();

/** THEVEL_DISABLE_BACKGROUND_TASKS=1: a command that reaches its timeout stops, and nothing can be moved. */
export function backgroundTasksDisabled(env: NodeJS.ProcessEnv = process.env): boolean {
  return env.THEVEL_DISABLE_BACKGROUND_TASKS === "1";
}

/** `alreadyShown` is what a foreground command printed before it moved: the agent has it, so it isn't new. */
export function registerBackgroundShell(child: ChildProcessWithoutNullStreams, command: string, alreadyShown = ""): string {
  const id = "bash_" + crypto.randomUUID().replace(/-/g, "").slice(0, 10);
  const shell: BackgroundShell = {
    id,
    command,
    pid: child.pid ?? -1,
    output: alreadyShown,
    readOffset: alreadyShown.length,
    dropped: 0,
    exitCode: null,
    done: false,
    enteredAt: Date.now(),
  };
  const append = (chunk: Buffer): void => {
    shell.output += chunk.toString("utf-8");
    if (shell.output.length > MAX_OUTPUT) {
      const cut = shell.output.length - MAX_OUTPUT;
      shell.output = shell.output.slice(cut);
      shell.dropped += cut;
      shell.readOffset = Math.max(0, shell.readOffset - cut);
    }
  };
  child.stdout.on("data", append);
  child.stderr.on("data", append);
  child.on("close", (code) => {
    shell.exitCode = code;
    shell.done = true;
  });
  child.on("error", (e) => {
    shell.output += "\n" + e.message;
    shell.done = true;
  });
  shells.set(id, shell);
  return id;
}

export interface BackgroundShellView {
  id: string;
  command: string;
  pid: number;
  running: boolean;
  exitCode: number | null;
  /** The end of its output, for showing what it is doing. */
  tail: string;
}

/** What is running in the background, for the process list. */
export function listBackgroundShells(): BackgroundShellView[] {
  return [...shells.values()].map((s) => ({
    id: s.id,
    command: s.command,
    pid: s.pid,
    running: !s.done,
    exitCode: s.exitCode,
    tail: s.output.slice(-2_000),
  }));
}

/** Stops one, for the Stop button in the process list. False when there is no such shell. */
export async function stopBackgroundShell(id: string): Promise<boolean> {
  const shell = shells.get(id);
  if (shell === undefined) return false;
  if (!shell.done) await killTree(shell.pid);
  return true;
}

/** How long a `-p` run stays open for each background command: 10 minutes, unless THEVEL_BACKGROUND_LIMIT_MS says otherwise. */
export function backgroundLimitMs(env: NodeJS.ProcessEnv = process.env): number {
  const set = Number(env.THEVEL_BACKGROUND_LIMIT_MS);
  return Number.isFinite(set) && set > 0 ? set : 10 * 60_000;
}

/**
 * Waits for background commands to end, stopping any that reach `limitMs` from when it
 * entered the background. For a run nobody is watching, so a dev server can't hold it open.
 */
export async function waitForBackgroundShells(limitMs: number, pollMs = 200): Promise<void> {
  while (true) {
    const running = [...shells.values()].filter((s) => !s.done);
    const now = Date.now();
    const over = running.filter((s) => now - s.enteredAt >= limitMs);
    await Promise.allSettled(over.map((s) => killTree(s.pid)));
    if (running.length === over.length) return;
    await new Promise((resolve) => setTimeout(resolve, pollMs));
  }
}

/** Stops every background shell, on server shutdown and when the CLI exits. */
export async function shutdownBackgroundShells(): Promise<void> {
  const running = [...shells.values()].filter((s) => !s.done);
  shells.clear();
  await Promise.allSettled(running.map((s) => killTree(s.pid)));
}

const OutputParams = z.object({
  shell_id: z.string().min(1),
  filter: z.string().optional().describe("Only return lines matching this regular expression."),
});

export const bashOutputTool = defineTool({
  name: "BashOutput",
  description: "Returns new output from a background shell, one started with Bash run_in_background or moved there from the foreground, and whether it is still running.",
  isReadOnly: true,
  parameters: OutputParams,
  async execute(input) {
    const a = OutputParams.parse(input);
    const shell = shells.get(a.shell_id);
    if (shell === undefined) return errorOut("Unknown shell: " + a.shell_id);
    let fresh = shell.output.slice(shell.readOffset);
    shell.readOffset = shell.output.length;
    if (a.filter !== undefined) {
      let pattern: RegExp;
      try {
        pattern = new RegExp(a.filter);
      } catch {
        return errorOut("Invalid filter: " + a.filter);
      }
      fresh = fresh.split(/\r?\n/).filter((line) => pattern.test(line)).join("\n");
    }
    const status = shell.done ? "exited with code " + String(shell.exitCode) : "still running";
    return textOut("[" + status + "]\n" + (fresh === "" ? "(no new output)" : fresh));
  },
});

const KillParams = z.object({ shell_id: z.string().min(1) });

export const killShellTool = defineTool({
  name: "KillShell",
  description: "Stops a background shell and its child processes.",
  isReadOnly: false,
  parameters: KillParams,
  async execute(input) {
    const a = KillParams.parse(input);
    const shell = shells.get(a.shell_id);
    if (shell === undefined) return errorOut("Unknown shell: " + a.shell_id);
    if (shell.done) return textOut("Already exited with code " + String(shell.exitCode));
    await killTree(shell.pid);
    return textOut("Stopped " + a.shell_id);
  },
});
