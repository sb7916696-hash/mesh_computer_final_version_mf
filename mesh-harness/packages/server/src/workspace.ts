/**
 * Workspace inspection (spec 14): active project directory, git branch/status,
 * AGENTS.md/CLAUDE.md detection and the fuzzy file list behind the UI's `@`
 * mention popover. Read-only; switching is validated here and coordinated with
 * in-flight sessions by the runtime manager.
 */
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import type { WorkspaceFilesResponse, WorkspaceGetResponse } from "@harness-studio/shared";
import { badRequest } from "./errors.js";

const SKIP_DIRS = new Set([
  ".git", "node_modules", "dist", "build", "out", "target", ".next", ".nuxt",
  ".turbo", ".cache", "coverage", ".venv", "venv", "__pycache__", ".idea", ".vscode",
]);

const SYMBOL_FILE_MAX_BYTES = 256 * 1024;
const SYMBOL_EXTENSIONS = new Set([
  ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".py", ".go", ".rs", ".java",
  ".kt", ".cs", ".rb", ".php", ".swift", ".c", ".h", ".cpp", ".hpp",
]);

const SYMBOL_RE = /^[ \t]*(?:export\s+)?(?:default\s+)?(?:async\s+)?(?:function|class|interface|type|enum|struct|trait|def|func|fn|const|let|var)\s+([A-Za-z_$][\w$]*)/gm;

export interface WorkspaceOptions {
  cwd: string;
  /** Overridable for tests (defaults to a `rg --version` probe). */
  ripgrep?: boolean;
}

export class WorkspaceController {
  private active: string;
  private readonly ripgrepAvailable: boolean;
  private fileCache: { at: number; cwd: string; files: string[] } | null = null;

  constructor(opts: WorkspaceOptions) {
    this.active = path.resolve(opts.cwd);
    this.ripgrepAvailable = opts.ripgrep ?? probeRipgrep();
  }

  get path(): string {
    return this.active;
  }

  hasRipgrep(): boolean {
    return this.ripgrepAvailable;
  }

  /** Validates and switches the active workspace directory. */
  set(candidate: string): WorkspaceGetResponse {
    const resolved = path.resolve(candidate);
    let stat: fs.Stats;
    try {
      stat = fs.statSync(resolved);
    } catch {
      throw badRequest(`Workspace does not exist: ${resolved}`);
    }
    if (!stat.isDirectory()) throw badRequest(`Workspace is not a directory: ${resolved}`);
    this.active = resolved;
    this.fileCache = null;
    return this.describe();
  }

  describe(): WorkspaceGetResponse {
    return {
      path: this.active,
      gitBranch: this.gitBranch(),
      gitStatus: this.gitStatus(),
      agentsMd: fs.existsSync(path.join(this.active, "AGENTS.md")),
      claudeMd: fs.existsSync(path.join(this.active, "CLAUDE.md")),
    };
  }

  /** Fuzzy file & symbol search for `@` autocomplete. */
  files(query: string | undefined, limit: number): WorkspaceFilesResponse {
    const cwd = this.active;
    const all = this.listFiles(cwd);
    const q = (query ?? "").trim();
    const ranked = q === ""
      ? all.slice(0, limit).map((p) => ({ path: p, score: 0 }))
      : all
          .map((p) => ({ path: p, score: fuzzyScore(p, q) }))
          .filter((entry) => entry.score >= 0)
          .sort((a, b) => b.score - a.score || a.path.length - b.path.length)
          .slice(0, limit);

    const files: WorkspaceFilesResponse["files"] = [];
    for (const [index, entry] of ranked.entries()) {
      const abs = path.join(cwd, entry.path);
      let size: number | undefined;
      try {
        size = fs.statSync(abs).size;
      } catch {
        size = undefined;
      }
      const item: WorkspaceFilesResponse["files"][number] = {
        path: entry.path,
        type: "file",
        ...(size !== undefined ? { size } : {}),
      };
      if (index < 5) {
        const symbols = extractSymbols(abs);
        if (symbols.length > 0) item.symbols = symbols;
      }
      files.push(item);
    }

    // with an empty query, expose top-level directories first for navigation
    if (q === "") {
      for (const dir of this.listTopLevelDirs(cwd)) {
        if (files.length >= limit) break;
        files.unshift({ path: dir + "/", type: "directory" });
      }
      files.splice(limit);
    }
    return { files };
  }

  private listFiles(cwd: string): string[] {
    const now = Date.now();
    if (this.fileCache !== null && this.fileCache.cwd === cwd && now - this.fileCache.at < 5_000) {
      return this.fileCache.files;
    }
    let files: string[] = [];
    if (this.ripgrepAvailable) {
      try {
        const out = execFileSync(
          "rg",
          ["--files", "--hidden", "--glob", "!.git/**", "--glob", "!node_modules/**"],
          { cwd, encoding: "utf-8", timeout: 2_000, windowsHide: true, maxBuffer: 8 * 1024 * 1024 },
        );
        files = out.split(/\r?\n/).filter((line) => line.length > 0).map(normalize);
      } catch {
        files = [];
      }
    }
    if (files.length === 0) files = walkFiles(cwd, cwd, 0, 5_000).map(normalize);
    this.fileCache = { at: now, cwd, files };
    return files;
  }

  private listTopLevelDirs(cwd: string): string[] {
    try {
      return fs.readdirSync(cwd, { withFileTypes: true })
        .filter((entry) => entry.isDirectory() && !SKIP_DIRS.has(entry.name) && !entry.name.startsWith("."))
        .map((entry) => entry.name)
        .sort();
    } catch {
      return [];
    }
  }

  private gitBranch(): string | null {
    return this.git(["rev-parse", "--abbrev-ref", "HEAD"])?.trim() || null;
  }

  private gitStatus(): string | null {
    const out = this.git(["status", "--porcelain"]);
    if (out === null) return null;
    const trimmed = out.trim();
    return trimmed.length === 0 ? "clean" : trimmed;
  }

  private git(args: string[]): string | null {
    try {
      return execFileSync("git", ["-C", this.active, ...args], {
        encoding: "utf-8",
        timeout: 2_000,
        windowsHide: true,
        stdio: ["ignore", "pipe", "ignore"],
      });
    } catch {
      return null;
    }
  }
}

/**
 * Resolves a caller-supplied workspace root. Missing/!directory is a bad
 * request (the body is invalid), not a 404 on the route itself.
 */
export function requireDirectory(dir: string): string {
  const resolved = path.resolve(dir);
  let stat: fs.Stats;
  try {
    stat = fs.statSync(resolved);
  } catch {
    throw badRequest(`Directory not found: ${resolved}`);
  }
  if (!stat.isDirectory()) throw badRequest(`Not a directory: ${resolved}`);
  return resolved;
}

function normalize(p: string): string {
  return p.split(path.sep).join("/");
}

function probeRipgrep(): boolean {
  try {
    execFileSync("rg", ["--version"], { timeout: 1_500, stdio: "ignore", windowsHide: true });
    return true;
  } catch {
    return false;
  }
}

function walkFiles(root: string, dir: string, depth: number, budget: number): string[] {
  if (depth > 12) return [];
  let entries: fs.Dirent[];
  try {
    entries = fs.readdirSync(dir, { withFileTypes: true });
  } catch {
    return [];
  }
  const out: string[] = [];
  for (const entry of entries) {
    if (out.length >= budget) break;
    if (entry.name.startsWith(".") && entry.name !== ".harness") continue;
    const abs = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      if (SKIP_DIRS.has(entry.name)) continue;
      out.push(...walkFiles(root, abs, depth + 1, budget - out.length));
    } else if (entry.isFile()) {
      out.push(path.relative(root, abs));
    }
  }
  return out;
}

/**
 * Fuzzy score for a path against a query. Directories/substring hits rank
 * above subsequence matches; -1 means "no match".
 */
export function fuzzyScore(candidate: string, query: string): number {
  const haystack = candidate.toLowerCase();
  const needle = query.toLowerCase();
  if (needle.length === 0) return 1;

  const base = haystack.split("/").pop() ?? haystack;
  if (base.startsWith(needle)) return 1000 - candidate.length;
  const direct = haystack.lastIndexOf(needle);
  if (direct >= 0) return 600 - direct + (haystack.endsWith(needle) ? 50 : 0) - candidate.length * 0.01;

  // subsequence match with a contiguity bonus
  let cursor = 0;
  let score = 0;
  let streak = 0;
  for (const ch of needle) {
    const found = haystack.indexOf(ch, cursor);
    if (found < 0) return -1;
    if (found === cursor && cursor > 0) streak += 1;
    else streak = 0;
    score += 1 + streak * 0.5;
    cursor = found + 1;
  }
  return score - candidate.length * 0.02;
}

function extractSymbols(abs: string): string[] {
  const ext = path.extname(abs).toLowerCase();
  if (!SYMBOL_EXTENSIONS.has(ext)) return [];
  try {
    const stat = fs.statSync(abs);
    if (stat.size > SYMBOL_FILE_MAX_BYTES) return [];
    const head = fs.readFileSync(abs, "utf-8");
    const out: string[] = [];
    for (const match of head.matchAll(SYMBOL_RE)) {
      const name = match[1];
      if (name !== undefined && !out.includes(name)) out.push(name);
      if (out.length >= 8) break;
    }
    return out;
  } catch {
    return [];
  }
}
