/**
 * Terminal panel backend: shells for the user, started in the workspace. Uses a
 * real PTY when `node-pty` loads, and plain pipes otherwise. Children get the
 * same sanitized environment as agent commands, so vaulted credentials never
 * reach them. Output is kept in a bounded buffer so a reconnect can replay it.
 */
import { spawn, type ChildProcessWithoutNullStreams } from "node:child_process";
import crypto from "node:crypto";
import os from "node:os";

const REPLAY_BYTES = 128 * 1024;
const MAX_TERMINALS = 8;

export type TerminalSink = (event: "data" | "exit", payload: string) => void;

interface Backend {
  write(data: string): void;
  resize(cols: number, rows: number): void;
  kill(): void;
}

interface TerminalEntry {
  id: string;
  shell: string;
  pty: boolean;
  backend: Backend;
  buffer: string;
  sinks: Set<TerminalSink>;
  exited: boolean;
}

interface PtyProcess {
  onData(cb: (data: string) => void): void;
  onExit(cb: (event: { exitCode: number }) => void): void;
  write(data: string): void;
  resize(cols: number, rows: number): void;
  kill(): void;
}

interface PtyModule {
  spawn(file: string, args: string[], options: Record<string, unknown>): PtyProcess;
}

export interface TerminalControllerOptions {
  cwd: () => string;
  env: () => NodeJS.ProcessEnv;
  log?: (level: "warn" | "error", message: string) => void;
  /** Injectable for tests; null forces the pipe backend. */
  loadPty?: () => Promise<PtyModule | null>;
}

function defaultShell(): string {
  if (os.platform() === "win32") return "powershell.exe";
  return process.env.SHELL ?? "/bin/sh";
}

async function loadNodePty(): Promise<PtyModule | null> {
  try {
    const mod = (await import("node-pty")) as unknown as PtyModule & { default?: PtyModule };
    return typeof mod.spawn === "function" ? mod : mod.default ?? null;
  } catch {
    return null;
  }
}

export class TerminalController {
  private readonly terminals = new Map<string, TerminalEntry>();
  private readonly loadPty: () => Promise<PtyModule | null>;

  constructor(private readonly opts: TerminalControllerOptions) {
    this.loadPty = opts.loadPty ?? loadNodePty;
  }

  async create(cols = 100, rows = 24): Promise<{ id: string; shell: string; pty: boolean }> {
    if (this.terminals.size >= MAX_TERMINALS) throw new Error("Too many open terminals");
    const shell = defaultShell();
    const entry: TerminalEntry = {
      id: "term_" + crypto.randomUUID().replace(/-/g, "").slice(0, 20),
      shell,
      pty: false,
      backend: { write() {}, resize() {}, kill() {} },
      buffer: "",
      sinks: new Set(),
      exited: false,
    };
    const pty = await this.loadPty();
    let started = false;
    if (pty !== null) {
      try {
        const child = pty.spawn(shell, [], {
          name: "xterm-256color",
          cols,
          rows,
          cwd: this.opts.cwd(),
          env: this.opts.env(),
        });
        entry.backend = child;
        entry.pty = true;
        child.onData((data) => this.emit(entry, data));
        child.onExit(({ exitCode }) => this.finish(entry, exitCode));
        started = true;
      } catch (e) {
        this.opts.log?.("warn", "PTY unavailable, using pipes: " + (e as Error).message);
      }
    }
    if (!started) entry.backend = this.startPipes(entry, shell);
    this.terminals.set(entry.id, entry);
    return { id: entry.id, shell, pty: entry.pty };
  }

  private startPipes(entry: TerminalEntry, shell: string): Backend {
    const args = os.platform() === "win32" ? ["-NoLogo", "-NoExit", "-Command", "-"] : ["-i"];
    const child: ChildProcessWithoutNullStreams = spawn(shell, args, {
      cwd: this.opts.cwd(),
      env: this.opts.env(),
      windowsHide: true,
    });
    child.stdout.on("data", (chunk: Buffer) => this.emit(entry, chunk.toString("utf-8")));
    child.stderr.on("data", (chunk: Buffer) => this.emit(entry, chunk.toString("utf-8")));
    child.on("error", (e) => this.emit(entry, "\r\n[failed to start " + shell + ": " + e.message + "]\r\n"));
    child.on("close", (code) => this.finish(entry, code ?? 0));
    return {
      write: (data) => {
        child.stdin.write(data);
      },
      resize: () => {},
      kill: () => {
        child.kill();
      },
    };
  }

  private emit(entry: TerminalEntry, data: string): void {
    entry.buffer = (entry.buffer + data).slice(-REPLAY_BYTES);
    for (const sink of entry.sinks) sink("data", data);
  }

  private finish(entry: TerminalEntry, code: number): void {
    entry.exited = true;
    for (const sink of entry.sinks) sink("exit", String(code));
    this.terminals.delete(entry.id);
  }

  has(id: string): boolean {
    return this.terminals.has(id);
  }

  /** Replays buffered output, then streams. Returns the detach function. */
  attach(id: string, sink: TerminalSink): () => void {
    const entry = this.terminals.get(id);
    if (entry === undefined) return () => {};
    if (entry.buffer !== "") sink("data", entry.buffer);
    entry.sinks.add(sink);
    return () => {
      entry.sinks.delete(sink);
    };
  }

  write(id: string, data: string): boolean {
    const entry = this.terminals.get(id);
    if (entry === undefined) return false;
    entry.backend.write(data);
    return true;
  }

  resize(id: string, cols: number, rows: number): boolean {
    const entry = this.terminals.get(id);
    if (entry === undefined) return false;
    try {
      entry.backend.resize(cols, rows);
    } catch {
      /* the process may be exiting */
    }
    return true;
  }

  close(id: string): boolean {
    const entry = this.terminals.get(id);
    if (entry === undefined) return false;
    this.terminals.delete(id);
    try {
      entry.backend.kill();
    } catch {
      /* already gone */
    }
    return true;
  }

  shutdown(): void {
    for (const id of [...this.terminals.keys()]) this.close(id);
  }
}
