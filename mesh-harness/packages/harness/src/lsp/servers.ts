/**
 * Which language servers exist and where their configuration comes from.
 *
 * Sources, lowest priority first:
 *   1. the built-in directory below (only for languages THE-VEL ships a
 *      server entry for; a server that is not installed is reported, not
 *      pretended to work)
 *   2. `.lsp.json` in an installed plugin
 *   3. `lspServers` in the user settings
 *   4. `.lsp.json` / `lsp.json` in the workspace and `lspServers` in the
 *      workspace settings (only in a trusted folder — they start processes)
 *
 * The file format is the documented plugin one: a map of server id ->
 * `{ command, args, extensionToLanguage }`.
 */
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";

export interface LspServerSpec {
  id: string;
  command: string;
  args: string[];
  /** extension (with the dot) -> LSP languageId */
  extensionToLanguage: Record<string, string>;
  env?: Record<string, string>;
  /** Shown when the command is missing, so the fix is one line away. */
  install?: string;
  /** Where this entry came from, for error messages. */
  source: "built-in" | "plugin" | "user" | "project";
}

const BUILTIN_SERVERS: LspServerSpec[] = [
  {
    id: "typescript",
    command: "typescript-language-server",
    args: ["--stdio"],
    extensionToLanguage: {
      ".ts": "typescript",
      ".mts": "typescript",
      ".cts": "typescript",
      ".tsx": "typescriptreact",
      ".js": "javascript",
      ".mjs": "javascript",
      ".cjs": "javascript",
      ".jsx": "javascriptreact",
    },
    install: "npm install -g typescript-language-server typescript",
    source: "built-in",
  },
  {
    id: "pyright",
    command: "pyright-langserver",
    args: ["--stdio"],
    extensionToLanguage: { ".py": "python", ".pyi": "python" },
    install: "npm install -g pyright",
    source: "built-in",
  },
  {
    id: "gopls",
    command: "gopls",
    args: [],
    extensionToLanguage: { ".go": "go" },
    install: "go install golang.org/x/tools/gopls@latest",
    source: "built-in",
  },
  {
    id: "rust-analyzer",
    command: "rust-analyzer",
    args: [],
    extensionToLanguage: { ".rs": "rust" },
    install: "rustup component add rust-analyzer",
    source: "built-in",
  },
  {
    id: "clangd",
    command: "clangd",
    args: [],
    extensionToLanguage: {
      ".c": "c",
      ".h": "c",
      ".cc": "cpp",
      ".cpp": "cpp",
      ".cxx": "cpp",
      ".hpp": "cpp",
      ".hxx": "cpp",
    },
    install: "install clangd (clang-tools) for your platform",
    source: "built-in",
  },
  {
    id: "lua",
    command: "lua-language-server",
    args: [],
    extensionToLanguage: { ".lua": "lua" },
    install: "install lua-language-server (https://luals.github.io/)",
    source: "built-in",
  },
  {
    id: "bash",
    command: "bash-language-server",
    args: ["start"],
    extensionToLanguage: { ".sh": "shellscript", ".bash": "shellscript" },
    install: "npm install -g bash-language-server",
    source: "built-in",
  },
];

export function builtinLspServers(): LspServerSpec[] {
  return BUILTIN_SERVERS.map((spec) => ({ ...spec }));
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function stringList(value: unknown): string[] | null {
  if (value === undefined) return [];
  if (!Array.isArray(value)) return null;
  return value.every((v) => typeof v === "string") ? (value as string[]) : null;
}

function stringMap(value: unknown): Record<string, string> | null {
  if (!isRecord(value)) return null;
  const out: Record<string, string> = {};
  for (const [key, raw] of Object.entries(value)) {
    if (typeof raw !== "string") return null;
    out[key] = raw;
  }
  return out;
}

/**
 * Reads one server map (`{ id: { command, args, extensionToLanguage } }`).
 * Unknown keys are ignored; a broken entry becomes an error, never a guess.
 */
export function parseLspServerMap(
  doc: unknown,
  source: LspServerSpec["source"],
  where: string,
): { servers: LspServerSpec[]; errors: string[] } {
  const servers: LspServerSpec[] = [];
  const errors: string[] = [];
  if (doc === undefined || doc === null) return { servers, errors };
  const map = isRecord(doc) && isRecord(doc.lspServers) ? doc.lspServers : doc;
  if (!isRecord(map)) {
    errors.push(where + ": expected a map of server id to { command, args, extensionToLanguage }");
    return { servers, errors };
  }
  for (const [id, raw] of Object.entries(map)) {
    if (!isRecord(raw)) {
      errors.push(where + ": " + id + " must be an object");
      continue;
    }
    const command = typeof raw.command === "string" ? raw.command.trim() : "";
    if (command === "") {
      errors.push(where + ": " + id + " needs a command");
      continue;
    }
    const args = stringList(raw.args);
    if (args === null) {
      errors.push(where + ": " + id + ".args must be a list of strings");
      continue;
    }
    const extensionToLanguage = stringMap(raw.extensionToLanguage ?? raw.extensionMap ?? raw.extensions);
    if (extensionToLanguage === null || Object.keys(extensionToLanguage).length === 0) {
      errors.push(where + ": " + id + " needs extensionToLanguage, e.g. { \".ts\": \"typescript\" }");
      continue;
    }
    const normalizedExtensions: Record<string, string> = {};
    for (const [ext, language] of Object.entries(extensionToLanguage)) {
      normalizedExtensions[(ext.startsWith(".") ? ext : "." + ext).toLowerCase()] = language;
    }
    const env = raw.env === undefined ? {} : stringMap(raw.env);
    if (env === null) {
      errors.push(where + ": " + id + ".env must be a map of strings");
      continue;
    }
    servers.push({
      id,
      command,
      args,
      extensionToLanguage: normalizedExtensions,
      ...(Object.keys(env).length > 0 ? { env } : {}),
      ...(typeof raw.install === "string" ? { install: raw.install } : {}),
      source,
    });
  }
  return { servers, errors };
}

function readJsonFile(file: string): unknown {
  try {
    return JSON.parse(fs.readFileSync(file, "utf-8"));
  } catch (error) {
    throw new Error(file + ": " + (error as Error).message);
  }
}

export interface LspConfigOptions {
  workspaceRoot: string;
  home?: string;
  /** Project files only apply in a trusted folder. */
  allowed: boolean;
  /** `.lsp.json` content already loaded from plugins. */
  pluginServers?: LspServerSpec[];
}

export interface LspConfigResult {
  servers: LspServerSpec[];
  warnings: string[];
}

/** Merges every source by server id; a later source overrides an earlier one. */
export function loadLspServers(options: LspConfigOptions): LspConfigResult {
  const home = options.home ?? os.homedir();
  const root = path.resolve(options.workspaceRoot);
  const servers = new Map<string, LspServerSpec>();
  const warnings: string[] = [];
  const add = (list: LspServerSpec[]): void => {
    for (const spec of list) servers.set(spec.id, spec);
  };
  const read = (file: string, source: LspServerSpec["source"]): void => {
    if (!fs.existsSync(file)) return;
    try {
      const parsed = parseLspServerMap(readJsonFile(file), source, file);
      add(parsed.servers);
      warnings.push(...parsed.errors);
    } catch (error) {
      warnings.push((error as Error).message);
    }
  };
  const readSettings = (file: string, source: LspServerSpec["source"]): void => {
    if (!fs.existsSync(file)) return;
    try {
      const doc: unknown = readJsonFile(file);
      const section = isRecord(doc) ? doc.lspServers : undefined;
      if (section === undefined) return;
      const parsed = parseLspServerMap(section, source, file + " lspServers");
      add(parsed.servers);
      warnings.push(...parsed.errors);
    } catch (error) {
      warnings.push((error as Error).message);
    }
  };

  add(builtinLspServers());
  if (options.pluginServers !== undefined) add(options.pluginServers);
  readSettings(path.join(home, ".harness", "settings.json"), "user");
  if (options.allowed) {
    read(path.join(root, ".lsp.json"), "project");
    read(path.join(root, "lsp.json"), "project");
    readSettings(path.join(root, ".harness", "settings.json"), "project");
  }
  return { servers: [...servers.values()], warnings };
}

/** The configured server whose extension map covers this file, if any. */
export function serverForFile(servers: LspServerSpec[], file: string): LspServerSpec | undefined {
  const ext = path.extname(file).toLowerCase();
  return servers.find((spec) => spec.extensionToLanguage[ext] !== undefined);
}

/** True when `command` resolves on PATH (no shell, no network). */
export function commandAvailable(
  command: string,
  probe: typeof spawnSync = spawnSync,
): boolean {
  if (path.isAbsolute(command)) return fs.existsSync(command);
  const result = probe(process.platform === "win32" ? "where" : "which", [command], {
    encoding: "utf-8",
    windowsHide: true,
  });
  return result.status === 0;
}
