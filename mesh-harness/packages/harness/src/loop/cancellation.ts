/**
 * Cancellation plumbing (spec 1 step 8): a per-turn registry of spawned child
 * processes so abort kills whole process trees, and helpers to merge abort
 * signals with per-tool timeouts.
 */
import { execFile, spawn } from "node:child_process";
import { promisify } from "node:util";
import { isWindows } from "../platform.js";
import { gitBashDescendants, gitBashPs, resolveShell } from "../shell.js";

const run = promisify(execFile);

export class ProcessRegistry {
  private pids = new Set<number>();
  /** This loop's running foreground commands, each able to move itself to the background. */
  private movable = new Set<() => void>();
  /** The same for commands its subagents are running. */
  private nested = new Set<() => void>();

  /** Set while queued messages wait to be read: a command started now moves aside at once. */
  moveNewCommands = false;

  /** `parent` is the registry of the loop that started this one, for a subagent. */
  constructor(private readonly parent?: ProcessRegistry) {}

  /** A subagent's moved commands stay tracked here, so they still end with its run. */
  get endsMovedCommands(): boolean {
    return this.parent !== undefined;
  }

  /** Lists a running command as movable; the result takes it off the list. */
  offerMove(move: () => void): () => void {
    this.movable.add(move);
    for (let up = this.parent; up !== undefined; up = up.parent) up.nested.add(move);
    return () => {
      this.movable.delete(move);
      for (let up = this.parent; up !== undefined; up = up.parent) up.nested.delete(move);
    };
  }

  /** Moves running commands to the background, and says how many. */
  moveToBackground(includeSubagents = false): number {
    const targets = [...this.movable, ...(includeSubagents ? this.nested : [])];
    for (const move of targets) move();
    return targets.length;
  }

  track(pid: number): void {
    this.pids.add(pid);
  }

  untrack(pid: number): void {
    this.pids.delete(pid);
  }

  /** Kills every registered process tree; idempotent. */
  async killAll(): Promise<void> {
    const targets = [...this.pids];
    this.pids.clear();
    await Promise.allSettled(targets.map((pid) => killTree(pid)));
  }

  get size(): number {
    return this.pids.size;
  }
}

function taskkill(pid: number): Promise<void> {
  return new Promise<void>((resolve) => {
    const child = spawn("taskkill", ["/T", "/F", "/PID", String(pid)], {
      stdio: "ignore",
      windowsHide: true,
    });
    child.on("error", () => resolve());
    child.on("close", () => resolve());
  });
}

/** What a Git Bash command left that `taskkill /T` can't reach. Read before anything is killed. */
async function gitBashStrays(pid: number): Promise<number[]> {
  const shell = resolveShell();
  if (shell.kind !== "git-bash") return [];
  try {
    const options = { encoding: "utf-8", windowsHide: true, timeout: 8_000 } as const;
    const [windows, msys] = await Promise.all([
      run("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", "Get-CimInstance Win32_Process | ForEach-Object { \"$($_.ProcessId) $($_.ParentProcessId)\" }"], options),
      run(gitBashPs(shell.file), ["-el"], options),
    ]);
    const edges = windows.stdout.split(/\r?\n/).map((line) => line.trim().split(" ").map(Number));
    const tree = new Set([pid]);
    for (let grew = true; grew; ) {
      grew = false;
      for (const [child, parent] of edges) {
        if (child !== undefined && parent !== undefined && tree.has(parent) && !tree.has(child)) {
          tree.add(child);
          grew = true;
        }
      }
    }
    return gitBashDescendants(msys.stdout, tree);
  } catch {
    return [];
  }
}

/** Cross-platform process-tree kill (Windows: taskkill /T /F, plus what Git Bash hides from it). */
export async function killTree(pid: number): Promise<void> {
  if (isWindows()) {
    const strays = await gitBashStrays(pid);
    await taskkill(pid);
    await Promise.all(strays.map(taskkill));
  } else {
    try {
      process.kill(-pid, "SIGKILL"); // detached spawn => its own pgroup
    } catch {
      try {
        process.kill(pid, "SIGKILL");
      } catch {
        /* already gone */
      }
    }
  }
}

export class AbortError extends Error {
  constructor(message = "aborted") {
    super(message);
    this.name = "AbortError";
  }
}

/** Compose an external signal with a timeout into one controller. */
export function composeSignals(
  external: AbortSignal,
  timeoutMs: number | undefined,
): { signal: AbortSignal; timeoutHit: () => boolean; dispose: () => void } {
  const controller = new AbortController();
  let abortedByTimeout = false;
  const onAbort = () => controller.abort();
  let timer: NodeJS.Timeout | undefined;
  if (external.aborted) {
    onAbort();
  } else {
    external.addEventListener("abort", onAbort, { once: true });
  }
  if (timeoutMs && timeoutMs > 0) {
    timer = setTimeout(() => {
      abortedByTimeout = true;
      controller.abort();
    }, timeoutMs);
  }
  return {
    signal: controller.signal,
    timeoutHit: () => abortedByTimeout,
    dispose: () => {
      if (timer) clearTimeout(timer);
      external.removeEventListener("abort", onAbort);
    },
  };
}
