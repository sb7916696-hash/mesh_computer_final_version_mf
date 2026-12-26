/**
 * Memory files (spec 10 / master §7.1): workspace AGENTS.md (CLAUDE.md
 * read-compat) with `@path` import expansion into the system prompt. Bounds:
 * import depth ≤ 5, file ≤ 100 kB, ≤ 20 imports, total ≤ 150 kB with a
 * visible boundary notice; missing imports left as warning comments.
 */
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

export interface MemoryFile {
  /** absolute path of the root memory file (null when none exists) */
  path: string | null;
  /** final expanded text after imports ("" when none) */
  expanded: string;
  warnings: string[];
}

const MAX_FILE_BYTES = 100_000;
const MAX_TOTAL_CHARS = 150_000;
const MAX_IMPORTS = 20;
const MAX_DEPTH = 5;

function bufToText(p: string): string | null {
  try {
    const bytes = fs.readFileSync(p);
    const text = bytes.toString("utf-8");
    return bytes.length > MAX_FILE_BYTES ? text.slice(0, MAX_FILE_BYTES) + "\n<!-- [memory file truncated at 100kB boundary] -->" : text;
  } catch {
    return null;
  }
}

interface ImportState {
  imports: number;
  visited: Set<string>;
  warnings: string[];
}

/** Expands `@path` import lines relative to the referencing file's dir. */
function expandImports(dir: string, text: string, state: ImportState, depth: number): string {
  if (depth > MAX_DEPTH) return "<!-- [import depth limit (5) reached] -->";
  const lines = text.split(/\r?\n/);
  const out: string[] = [];
  for (const line of lines) {
    const m = /^@([\w./\\-]+)\s*$/.exec(line.trim());
    if (!m || m[1] === undefined) {
      out.push(line);
      continue;
    }
    if (state.imports >= MAX_IMPORTS) {
      out.push("<!-- [import cap (20) reached; omitted @import " + m[1] + "] -->");
      continue;
    }
    const rel = m[1];
    const abs = path.isAbsolute(rel) ? rel : path.resolve(dir, rel);
    const key = path.resolve(abs).toLowerCase();
    if (state.visited.has(key)) {
      out.push("<!-- [import cycle detected: " + rel + "] -->");
      continue;
    }
    state.imports += 1;
    state.visited.add(key);
    const text2 = bufToText(abs);
    if (text2 === null) {
      out.push("<!-- import-not-found: " + rel + " -->");
      state.warnings.push("memory import-not-found: " + rel);
      continue;
    }
    out.push(expandImports(path.dirname(abs), text2, state, depth + 1));
  }
  return out.join("\n");
}

export function loadMemoryFile(workspaceRoot: string, userHome = os.homedir()): MemoryFile {
  const candidates = [
    path.join(workspaceRoot, "AGENTS.md"),
    path.join(workspaceRoot, "CLAUDE.md"), // read-compat
    path.join(userHome, ".harness", "AGENTS.md"),
    path.join(userHome, ".claude", "CLAUDE.md"), // read-compat
  ];
  for (const p of candidates) {
    if (!fs.existsSync(p)) continue;
    const raw = bufToText(p);
    if (raw === null) continue; // unreadable → try next candidate
    const state: ImportState = { imports: 0, visited: new Set([path.resolve(p).toLowerCase()]), warnings: [] };
    const expanded = expandImports(path.dirname(p), raw, state, 0);
    const truncated =
      expanded.length > MAX_TOTAL_CHARS
        ? expanded.slice(0, MAX_TOTAL_CHARS) + "\n<!-- [memory block truncated at 150kB boundary] -->"
        : expanded;
    return { path: p, expanded: truncated.trim(), warnings: state.warnings };
  }
  return { path: null, expanded: "", warnings: [] };
}
