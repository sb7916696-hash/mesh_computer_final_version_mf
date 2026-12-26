/**
 * Owns one language-server process per configured server, started lazily the
 * first time a file of that language is touched. `Lsp` is the only caller.
 */
import path from "node:path";
import { pathToFileURL } from "node:url";
import { LanguageClient, LspUnavailableError, type Diagnostic } from "./client.js";
import {
  commandAvailable,
  loadLspServers,
  serverForFile,
  type LspServerSpec,
} from "./servers.js";

export interface LspManagerOptions {
  workspaceRoot: string;
  home?: string;
  /** Project `.lsp.json` / `lspServers` apply only in a trusted folder. */
  allowed: boolean;
  pluginServers?: LspServerSpec[];
  log?: (message: string) => void;
  /** Injectable for tests: is this command installed? */
  available?: (command: string) => boolean;
}

export interface LspServerStatus {
  id: string;
  command: string;
  source: LspServerSpec["source"];
  extensions: string[];
  available: boolean;
  running: boolean;
  install?: string;
}

export class LspManager {
  readonly servers: LspServerSpec[];
  readonly warnings: string[];
  private readonly options: LspManagerOptions;
  private readonly clients = new Map<string, LanguageClient>();
  private readonly starting = new Map<string, Promise<LanguageClient>>();
  private readonly availability = new Map<string, boolean>();
  private shutdownDone = false;

  constructor(options: LspManagerOptions) {
    this.options = options;
    const loaded = loadLspServers({
      workspaceRoot: options.workspaceRoot,
      ...(options.home !== undefined ? { home: options.home } : {}),
      allowed: options.allowed,
      ...(options.pluginServers !== undefined ? { pluginServers: options.pluginServers } : {}),
    });
    this.servers = loaded.servers;
    this.warnings = loaded.warnings;
  }

  get workspaceRoot(): string {
    return path.resolve(this.options.workspaceRoot);
  }

  serverFor(file: string): LspServerSpec | undefined {
    return serverForFile(this.servers, file);
  }

  status(): LspServerStatus[] {
    return this.servers.map((spec) => ({
      id: spec.id,
      command: spec.command,
      source: spec.source,
      extensions: Object.keys(spec.extensionToLanguage).sort(),
      available: this.isAvailable(spec),
      running: this.clients.get(spec.id)?.running === true,
      ...(spec.install !== undefined ? { install: spec.install } : {}),
    }));
  }

  private isAvailable(spec: LspServerSpec): boolean {
    const cached = this.availability.get(spec.id);
    if (cached !== undefined) return cached;
    const check = this.options.available ?? commandAvailable;
    let ok: boolean;
    try {
      ok = check(spec.command);
    } catch {
      ok = false;
    }
    this.availability.set(spec.id, ok);
    return ok;
  }

  /** The server for this file, started on first use. Throws a readable error. */
  async clientFor(file: string): Promise<{ client: LanguageClient; spec: LspServerSpec; absPath: string }> {
    const absPath = path.isAbsolute(file) ? file : path.resolve(this.workspaceRoot, file);
    const spec = this.serverFor(absPath);
    if (spec === undefined) {
      const extension = path.extname(absPath).toLowerCase() || "(none)";
      const covered = [...new Set(this.servers.flatMap((s) => Object.keys(s.extensionToLanguage)))].sort().join(" ");
      throw new LspUnavailableError(
        "No language server is configured for " + extension + " files." +
        (covered !== "" ? " Configured extensions: " + covered + "." : ""),
      );
    }
    if (!this.isAvailable(spec)) {
      throw new LspUnavailableError(
        spec.command + " is not installed or not on PATH, so " + spec.id + " cannot run." +
        (spec.install !== undefined ? " Install it with: " + spec.install : ""),
      );
    }
    const client = await this.ensureClient(spec);
    return { client, spec, absPath };
  }

  private async ensureClient(spec: LspServerSpec): Promise<LanguageClient> {
    const running = this.clients.get(spec.id);
    if (running?.running === true) return running;
    const pending = this.starting.get(spec.id);
    if (pending !== undefined) return pending;
    const client = new LanguageClient({
      command: spec.command,
      args: spec.args,
      cwd: this.workspaceRoot,
      ...(spec.env !== undefined ? { env: spec.env } : {}),
      ...(this.options.log !== undefined
        ? { onStderr: (line: string) => this.options.log?.("[" + spec.id + "] " + line) }
        : {}),
    });
    const started = (async () => {
      try {
        await client.start();
        this.clients.set(spec.id, client);
        return client;
      } catch (error) {
        throw error instanceof LspUnavailableError
          ? error
          : new LspUnavailableError(spec.command + " failed to start: " + (error as Error).message);
      } finally {
        this.starting.delete(spec.id);
      }
    })();
    this.starting.set(spec.id, started);
    return started;
  }

  async diagnostics(file: string, timeoutMs = 15_000): Promise<{ spec: LspServerSpec; absPath: string; diagnostics: Diagnostic[] | null }> {
    const { client, spec, absPath } = await this.clientFor(file);
    const { uri } = client.openDocument(absPath);
    const diagnostics = await client.waitForDiagnostics(uri, timeoutMs);
    return { spec, absPath, diagnostics };
  }

  private fileUri(absPath: string): string {
    return pathToFileURL(absPath).href;
  }

  async hover(file: string, line: number, character: number): Promise<{ spec: LspServerSpec; result: unknown }> {
    const { client, spec, absPath } = await this.clientFor(file);
    client.openDocument(absPath);
    const result = await client.request("textDocument/hover", {
      textDocument: { uri: this.fileUri(absPath) },
      position: position(line, character),
    });
    return { spec, result };
  }

  async definition(file: string, line: number, character: number): Promise<{ spec: LspServerSpec; result: unknown }> {
    const { client, spec, absPath } = await this.clientFor(file);
    client.openDocument(absPath);
    const result = await client.request("textDocument/definition", {
      textDocument: { uri: this.fileUri(absPath) },
      position: position(line, character),
    });
    return { spec, result };
  }

  async references(file: string, line: number, character: number): Promise<{ spec: LspServerSpec; result: unknown }> {
    const { client, spec, absPath } = await this.clientFor(file);
    client.openDocument(absPath);
    const result = await client.request("textDocument/references", {
      textDocument: { uri: this.fileUri(absPath) },
      position: position(line, character),
      context: { includeDeclaration: true },
    });
    return { spec, result };
  }

  async symbols(query: string): Promise<{ specs: LspServerSpec[]; results: Array<{ spec: LspServerSpec; result: unknown }> }> {
    const usable = this.servers.filter((spec) => this.isAvailable(spec));
    if (usable.length === 0) {
      throw new LspUnavailableError("No language server is installed, so workspace symbols are unavailable.");
    }
    const results: Array<{ spec: LspServerSpec; result: unknown }> = [];
    for (const spec of usable) {
      try {
        const client = await this.ensureClient(spec);
        results.push({ spec, result: await client.request("workspace/symbol", { query }, 20_000) });
      } catch (error) {
        results.push({ spec, result: { error: (error as Error).message } });
      }
    }
    return { specs: usable, results };
  }

  async shutdown(): Promise<void> {
    if (this.shutdownDone) return;
    this.shutdownDone = true;
    const pending = [...this.starting.values()];
    this.starting.clear();
    await Promise.allSettled(pending);
    const clients = [...this.clients.values()];
    this.clients.clear();
    await Promise.allSettled(clients.map((client) => client.shutdown()));
  }
}

/** The tool takes 1-based line and character; LSP counts both from zero. */
function position(line: number, character: number): { line: number; character: number } {
  return { line: Math.max(0, Math.floor(line) - 1), character: Math.max(0, Math.floor(character) - 1) };
}
