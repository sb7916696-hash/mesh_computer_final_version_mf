/**
 * Minimal LSP client over stdio.
 *
 * The protocol is JSON-RPC 2.0 with `Content-Length` framing (the same shape
 * the Language Server Protocol and DAP use), so this file owns two things:
 * framing and the request/notification bookkeeping. Everything language
 * specific lives in `servers.ts` / `manager.ts`, and the model only sees the
 * `Lsp` tool.
 */
import { spawn, type ChildProcess } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { version } from "../meta.js";

export interface JsonRpcRequest {
  jsonrpc: "2.0";
  id: number;
  method: string;
  params?: unknown;
}

export interface JsonRpcNotification {
  jsonrpc: "2.0";
  method: string;
  params?: unknown;
}

export interface JsonRpcResponse {
  jsonrpc: "2.0";
  id: number | string | null;
  result?: unknown;
  error?: { code: number; message: string; data?: unknown };
}

export type JsonRpcMessage = JsonRpcRequest | JsonRpcNotification | JsonRpcResponse;

/** `Content-Length: <bytes>\r\n\r\n<body>`. The length is bytes, never characters. */
export function encodeMessage(message: unknown): Buffer {
  const body = Buffer.from(JSON.stringify(message), "utf-8");
  return Buffer.concat([Buffer.from("Content-Length: " + body.length + "\r\n\r\n", "ascii"), body]);
}

/**
 * Splits a byte stream into messages. Incomplete input stays buffered, so a
 * chunk boundary in the middle of a header or body is harmless.
 */
export class MessageDecoder {
  private buffer: Buffer = Buffer.alloc(0);

  push(chunk: Buffer): JsonRpcMessage[] {
    this.buffer = Buffer.concat([this.buffer, chunk]);
    const out: JsonRpcMessage[] = [];
    for (;;) {
      const headerEnd = this.buffer.indexOf("\r\n\r\n");
      if (headerEnd < 0) return out;
      const header = this.buffer.subarray(0, headerEnd).toString("ascii");
      const match = /(?:^|\r\n)Content-Length:\s*(\d+)\s*(?:\r\n|$)/i.exec(header);
      const length = match?.[1] !== undefined ? Number(match[1]) : NaN;
      if (!Number.isFinite(length) || length < 0) {
        // A malformed header cannot be skipped safely: drop the block.
        this.buffer = this.buffer.subarray(headerEnd + 4);
        continue;
      }
      const bodyStart = headerEnd + 4;
      if (this.buffer.length < bodyStart + length) return out;
      const body = this.buffer.subarray(bodyStart, bodyStart + length).toString("utf-8");
      this.buffer = this.buffer.subarray(bodyStart + length);
      try {
        const parsed: unknown = JSON.parse(body);
        if (typeof parsed === "object" && parsed !== null) out.push(parsed as JsonRpcMessage);
      } catch {
        // A server that sends non-JSON is broken; ignore that one message and
        // let the request timeouts surface the problem.
      }
    }
  }
}

export interface Position {
  line: number;
  character: number;
}

export interface Range {
  start: Position;
  end: Position;
}

export interface Diagnostic {
  range: Range;
  severity?: 1 | 2 | 3 | 4;
  code?: string | number;
  source?: string;
  message: string;
}

export interface LspDocument {
  uri: string;
  version: number;
  text: string;
}

export interface LanguageClientOptions {
  command: string;
  args: string[];
  cwd: string;
  env?: Record<string, string>;
  /** Called with a line of server stderr, for the session log. */
  onStderr?: (line: string) => void;
}

export class LspUnavailableError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "LspUnavailableError";
  }
}

export class LanguageClient {
  private readonly options: LanguageClientOptions;
  private child: ChildProcess | null = null;
  private readonly decoder = new MessageDecoder();
  private nextId = 1;
  private readonly pending = new Map<number, { resolve: (value: unknown) => void; reject: (error: Error) => void; timer: ReturnType<typeof setTimeout> }>();
  private readonly documents = new Map<string, LspDocument>();
  private readonly diagnostics = new Map<string, Diagnostic[]>();
  private readonly diagnosticWaiters = new Map<string, Array<() => void>>();
  private initialized = false;
  private closing = false;
  private stderrTail = "";

  constructor(options: LanguageClientOptions) {
    this.options = options;
  }

  get running(): boolean {
    return this.child !== null && !this.closing;
  }

  get stderr(): string {
    return this.stderrTail.slice(-2000);
  }

  async start(timeoutMs = 20_000): Promise<void> {
    if (this.initialized) return;
    const child = spawn(this.options.command, this.options.args, {
      cwd: this.options.cwd,
      env: { ...process.env, ...this.options.env },
      stdio: ["pipe", "pipe", "pipe"],
      windowsHide: true,
    });
    this.child = child;
    child.stdout?.on("data", (chunk: Buffer) => {
      for (const message of this.decoder.push(chunk)) this.handle(message);
    });
    child.stderr?.on("data", (chunk: Buffer) => {
      const text = chunk.toString("utf-8");
      this.stderrTail = (this.stderrTail + text).slice(-4000);
      for (const line of text.split(/\r?\n/)) {
        if (line.trim() !== "") this.options.onStderr?.(line);
      }
    });
    const exited = new Promise<never>((_, reject) => {
      child.once("error", (error: NodeJS.ErrnoException) => {
        this.child = null;
        reject(new LspUnavailableError(
          error.code === "ENOENT"
            ? this.options.command + " is not installed or not on PATH"
            : this.options.command + " could not start: " + error.message,
        ));
      });
      child.once("exit", (code) => {
        this.child = null;
        if (!this.closing) {
          const tail = this.stderrTail.trim().split(/\r?\n/).slice(-3).join(" ");
          reject(new Error(this.options.command + " exited with code " + String(code) + (tail !== "" ? ": " + tail : "")));
        }
      });
    });
    const root = pathToFileURL(path.resolve(this.options.cwd)).href;
    const initialize = this.request<unknown>("initialize", {
      processId: process.pid,
      clientInfo: { name: "THE-VEL", version },
      rootUri: root,
      rootPath: path.resolve(this.options.cwd),
      workspaceFolders: [{ uri: root, name: path.basename(path.resolve(this.options.cwd)) }],
      capabilities: {
        general: { positionEncodings: ["utf-16"] },
        workspace: { symbol: {}, workspaceFolders: true, configuration: true },
        textDocument: {
          synchronization: { dynamicRegistration: false, didSave: true, willSave: false },
          hover: { contentFormat: ["markdown", "plaintext"] },
          definition: {},
          references: {},
          documentSymbol: {},
          publishDiagnostics: { relatedInformation: true, versionSupport: true },
        },
        window: { workDoneProgress: false, showMessage: {} },
      },
    }, timeoutMs);
    await Promise.race([initialize, exited]);
    this.initialized = true;
    this.notify("initialized", {});
  }

  private handle(message: JsonRpcMessage): void {
    if ("id" in message && (typeof message.id === "number" || typeof message.id === "string")) {
      const id = typeof message.id === "number" ? message.id : Number(message.id);
      // Server -> client request (workspace/configuration, registerCapability…)
      if (!("result" in message) && !("error" in message) && "method" in message) {
        this.answerServerRequest(id, message.method, message.params);
        return;
      }
      const waiter = this.pending.get(id);
      if (waiter === undefined) return;
      this.pending.delete(id);
      clearTimeout(waiter.timer);
      const error = "error" in message ? message.error : undefined;
      if (error !== undefined) waiter.reject(new Error(error.message + " (" + String(error.code) + ")"));
      else waiter.resolve((message as JsonRpcResponse).result);
      return;
    }
    if ("method" in message) {
      if (message.method === "textDocument/publishDiagnostics") {
        const params = message.params as { uri?: unknown; diagnostics?: unknown } | undefined;
        if (typeof params?.uri === "string" && Array.isArray(params.diagnostics)) {
          this.diagnostics.set(params.uri, params.diagnostics as Diagnostic[]);
          for (const wake of this.diagnosticWaiters.get(params.uri) ?? []) wake();
          this.diagnosticWaiters.delete(params.uri);
        }
      }
      return;
    }
  }

  /** Servers may ask the client things during startup; always answer, never hang. */
  private answerServerRequest(id: number, method: string, params: unknown): void {
    let result: unknown = null;
    if (method === "workspace/configuration") {
      const request = params as { items?: unknown } | undefined;
      result = Array.isArray(request?.items) ? request.items.map(() => null) : [];
    }
    this.send({ jsonrpc: "2.0", id, result });
  }

  private send(message: unknown): void {
    if (this.child?.stdin === null || this.child?.stdin === undefined) {
      throw new Error("The language server is not running");
    }
    this.child.stdin.write(encodeMessage(message));
  }

  request<T>(method: string, params: unknown, timeoutMs = 20_000): Promise<T> {
    const id = this.nextId++;
    return new Promise<T>((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error("Language server did not answer " + method + " within " + Math.round(timeoutMs / 1000) + "s"));
      }, timeoutMs);
      timer.unref?.();
      this.pending.set(id, {
        resolve: (value) => resolve(value as T),
        reject,
        timer,
      });
      try {
        this.send({ jsonrpc: "2.0", id, method, params });
      } catch (error) {
        clearTimeout(timer);
        this.pending.delete(id);
        reject(error as Error);
      }
    });
  }

  notify(method: string, params: unknown): void {
    try {
      this.send({ jsonrpc: "2.0", method, params });
    } catch { /* a dead server surfaces on the next request */ }
  }

  /** Opens (or refreshes) a document. Returns the text the server now has. */
  openDocument(absPath: string): { text: string; uri: string } {
    const uri = pathToFileURL(absPath).href;
    const text = fs.readFileSync(absPath, "utf-8");
    const existing = this.documents.get(uri);
    if (existing === undefined) {
      this.documents.set(uri, { uri, version: 1, text });
      this.notify("textDocument/didOpen", {
        textDocument: { uri, languageId: languageIdFor(absPath), version: 1, text },
      });
    } else if (existing.text !== text) {
      const version = existing.version + 1;
      this.documents.set(uri, { uri, version, text });
      this.notify("textDocument/didChange", {
        textDocument: { uri, version },
        contentChanges: [{ text }],
      });
    } else {
      this.notify("textDocument/didSave", { textDocument: { uri }, text: existing.text });
    }
    return { text, uri };
  }

  /** Resolves when the server publishes diagnostics for this uri, or the timeout ends. */
  async waitForDiagnostics(uri: string, timeoutMs: number): Promise<Diagnostic[] | null> {
    const known = this.diagnostics.get(uri);
    if (known !== undefined) return known;
    const arrived = await new Promise<boolean>((resolve) => {
      const list = this.diagnosticWaiters.get(uri) ?? [];
      const timer = setTimeout(() => {
        this.diagnosticWaiters.set(uri, (this.diagnosticWaiters.get(uri) ?? []).filter((w) => w !== wake));
        resolve(false);
      }, timeoutMs);
      timer.unref?.();
      const wake = (): void => {
        clearTimeout(timer);
        resolve(true);
      };
      list.push(wake);
      this.diagnosticWaiters.set(uri, list);
    });
    return arrived ? this.diagnostics.get(uri) ?? [] : null;
  }

  async shutdown(timeoutMs = 3_000): Promise<void> {
    if (this.child === null) return;
    this.closing = true;
    try {
      await this.request("shutdown", null, timeoutMs);
      this.notify("exit", null);
    } catch {
      // Servers that ignore shutdown still get killed below.
    }
    const child = this.child;
    this.child = null;
    if (child !== null && child.exitCode === null) {
      child.kill();
      await new Promise<void>((resolve) => {
        const timer = setTimeout(() => { child.kill("SIGKILL"); resolve(); }, 2_000);
        timer.unref?.();
        child.once("exit", () => { clearTimeout(timer); resolve(); });
      });
    }
    for (const waiter of this.pending.values()) {
      clearTimeout(waiter.timer);
      waiter.reject(new Error("Language server stopped"));
    }
    this.pending.clear();
    this.documents.clear();
    this.diagnostics.clear();
    for (const waiters of this.diagnosticWaiters.values()) for (const wake of waiters) wake();
    this.diagnosticWaiters.clear();
    this.initialized = false;
  }
}

const LANGUAGE_BY_EXTENSION: Record<string, string> = {
  ".ts": "typescript",
  ".mts": "typescript",
  ".cts": "typescript",
  ".tsx": "typescriptreact",
  ".js": "javascript",
  ".mjs": "javascript",
  ".cjs": "javascript",
  ".jsx": "javascriptreact",
  ".py": "python",
  ".pyi": "python",
  ".go": "go",
  ".rs": "rust",
  ".c": "c",
  ".h": "c",
  ".cc": "cpp",
  ".cpp": "cpp",
  ".cxx": "cpp",
  ".hpp": "cpp",
  ".hxx": "cpp",
  ".lua": "lua",
  ".sh": "shellscript",
  ".bash": "shellscript",
};

export function languageIdFor(absPath: string): string {
  return LANGUAGE_BY_EXTENSION[path.extname(absPath).toLowerCase()] ?? "plaintext";
}

/** `file:///…` back to an OS path (the only URI scheme servers send us). */
export function uriToPath(uri: string): string {
  try {
    return fileURLToPath(uri);
  } catch {
    return uri;
  }
}
