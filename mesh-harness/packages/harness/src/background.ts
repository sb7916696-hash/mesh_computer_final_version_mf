/**
 * Background sessions from the CLI: `thevel bg "<task>"` runs a task in its own
 * process and returns at once, with `list`, `logs` and `stop` to follow it. Nobody is
 * there to answer a permission prompt, so anything that would ask is refused unless
 * the task was started with a looser `--permission-mode` or `--allowedTools`.
 */
import { spawn, spawnSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

export interface BackgroundJob {
  id: string;
  pid: number;
  task: string;
  cwd: string;
  startedAt: number;
}

function jobsDir(home: string): string {
  return path.join(home, ".harness", "background");
}

function jobFile(home: string, id: string): string {
  if (!/^bg_[a-z0-9]+$/.test(id)) throw new Error("Unknown background task: " + id);
  return path.join(jobsDir(home), id + ".json");
}

export function startBackground(task: string, flags: string[], cwd: string, home = os.homedir()): BackgroundJob {
  fs.mkdirSync(jobsDir(home), { recursive: true });
  const id = "bg_" + randomUUID().replace(/-/g, "").slice(0, 10);
  const log = fs.openSync(path.join(jobsDir(home), id + ".log"), "a");
  const cli = fileURLToPath(new URL("./cli.js", import.meta.url));
  const child = spawn(process.execPath, [cli, "-p", task, "--cwd", cwd, ...flags], {
    detached: true,
    windowsHide: true,
    stdio: ["ignore", log, log],
  });
  fs.closeSync(log);
  child.unref();
  const job: BackgroundJob = { id, pid: child.pid ?? -1, task, cwd, startedAt: Date.now() };
  fs.writeFileSync(jobFile(home, id), JSON.stringify(job, null, 2) + "\n", "utf-8");
  return job;
}

function isRunning(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

export function listBackground(home = os.homedir()): Array<BackgroundJob & { running: boolean }> {
  let files: string[];
  try {
    files = fs.readdirSync(jobsDir(home));
  } catch {
    return [];
  }
  return files
    .filter((f) => f.endsWith(".json"))
    .flatMap((f) => {
      try {
        const job = JSON.parse(fs.readFileSync(path.join(jobsDir(home), f), "utf-8")) as BackgroundJob;
        return [{ ...job, running: isRunning(job.pid) }];
      } catch {
        return [];
      }
    })
    .sort((a, b) => b.startedAt - a.startedAt);
}

export function backgroundLog(id: string, home = os.homedir()): string {
  jobFile(home, id);
  try {
    return fs.readFileSync(path.join(jobsDir(home), id + ".log"), "utf-8");
  } catch {
    throw new Error("Unknown background task: " + id);
  }
}

export function stopBackground(id: string, home = os.homedir()): boolean {
  const job = listBackground(home).find((j) => j.id === id);
  if (job === undefined) throw new Error("Unknown background task: " + id);
  if (!job.running) return false;
  if (process.platform === "win32") spawnSync("taskkill", ["/T", "/F", "/PID", String(job.pid)], { windowsHide: true });
  else process.kill(job.pid, "SIGTERM");
  return true;
}

export function runBackgroundCommand(argv: string[], home = os.homedir()): string {
  const [action, id] = argv;
  if (action === "list" || action === undefined) {
    const jobs = listBackground(home);
    if (jobs.length === 0) return "No background tasks.";
    return jobs.map((j) => j.id + "  " + (j.running ? "running" : "finished") + "  " + j.task.slice(0, 70)).join("\n");
  }
  if (action === "logs" && id !== undefined) return backgroundLog(id, home);
  if (action === "stop" && id !== undefined) return stopBackground(id, home) ? "Stopped " + id : id + " had already finished.";
  throw new Error("Usage: thevel bg \"<task>\" [flags] | thevel bg list | thevel bg logs <id> | thevel bg stop <id>");
}
