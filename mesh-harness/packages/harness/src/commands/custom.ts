/**
 * Custom markdown slash commands (spec 7 / master §7.4): scan
 * `%USERPROFILE%\.harness\commands\**`, `<workspace>\.harness\commands\**` and
 * `<workspace>\.claude\commands\**` (read-compat) for `*.md`, parse the
 * frontmatter, and expand `$ARGUMENTS`, `$1`..`$9` and `@file` references at
 * submit time. Built-ins win on id collision (warning on load).
 */
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

export interface CustomCommand {
  /** path-derived id without leading slash: `teams/release.md` → `teams/release` */
  id: string;
  description?: string;
  /** frontmatter `allowed-tools` (comma list) — intersected with mode rules at submit */
  allowedTools?: string[];
  model?: string;
  /** markdown body with placeholders (expansion happens per submission) */
  body: string;
}

const MAX_DEPTH = 6;
const MAX_FILE_CHARS = 50_000;

export interface CommandRootSpec {
  dir: string;
  source: "user" | "project" | "compat";
  /** namespaces ids: a plugin's `deploy` is invoked as `/<plugin>:deploy` */
  idPrefix?: string;
}

/** Standard discovery roots (later sources win on id conflicts). */
export function commandRoots(workspaceRoot: string, userHome = os.homedir()): CommandRootSpec[] {
  return [
    { dir: path.join(userHome, ".claude", "commands"), source: "compat" },
    { dir: path.join(userHome, ".harness", "commands"), source: "user" },
    { dir: path.join(workspaceRoot, ".harness", "commands"), source: "project" },
    { dir: path.join(workspaceRoot, ".claude", "commands"), source: "compat" },
  ];
}

function parseFrontmatter(raw: string): { data: Record<string, string>; body: string } {
  const m = /^---\r?\n([\s\S]*?)\r?\n---\r?\n?/.exec(raw);
  if (!m) return { data: {}, body: raw };
  const head = m[1] ?? "";
  const data: Record<string, string> = {};
  for (const line of head.split(/\r?\n/)) {
    const kv = /^([\w-]+):\s*(.*)$/.exec(line.trim());
    if (kv && kv[1] !== undefined && kv[2] !== undefined) {
      data[kv[1]] = kv[2].trim().replace(/^["']|["']$/g, "");
    }
  }
  return { data, body: raw.slice((m[0] ?? "").length) };
}

function collectMd(dir: string, depth: number, out: string[]): void {
  if (depth > MAX_DEPTH) return;
  let entries: fs.Dirent[];
  try {
    entries = fs.readdirSync(dir, { withFileTypes: true });
  } catch {
    return;
  }
  for (const e of entries) {
    if (e.name.startsWith(".") || e.name === "node_modules") continue;
    const p = path.join(dir, e.name);
    if (e.isDirectory()) collectMd(p, depth + 1, out);
    else if (e.isFile() && e.name.toLowerCase().endsWith(".md")) out.push(p);
  }
}

export interface LoadedCommands {
  commands: Map<string, CustomCommand>;
  warnings: string[];
}

/** Scans every root; later roots overwrite earlier ones on the same id. */
export function loadCustomCommands(roots: CommandRootSpec[]): LoadedCommands {
  const commands = new Map<string, CustomCommand>();
  const warnings: string[] = [];
  for (const root of roots) {
    const files: string[] = [];
    collectMd(root.dir, 0, files);
    files.sort(); // deterministic within a source
    for (const file of files) {
      let raw: string;
      try {
        raw = fs.readFileSync(file, "utf-8");
      } catch {
        warnings.push("unreadable command file skipped: " + file);
        continue;
      }
      const { data, body } = parseFrontmatter(raw);
      const rel = path.relative(root.dir, file).split(path.sep).join("/");
      const baseId = rel.slice(0, -3); // strip .md
      const id = root.idPrefix !== undefined ? root.idPrefix + ":" + baseId.split("/").join(":") : baseId;
      const truncated =
        body.length > MAX_FILE_CHARS
          ? body.slice(0, MAX_FILE_CHARS) + "\n\n[command body truncated at 50kB boundary]"
          : body;
      const allowed = data["allowed-tools"];
      commands.set(id, {
        id,
        description: data.description,
        allowedTools: allowed !== undefined && allowed !== ""
          ? allowed.split(",").map((t) => t.trim()).filter((t) => t.length > 0)
          : undefined,
        model: data.model || undefined,
        body: truncated,
      });
    }
  }
  return { commands, warnings };
}

/** Shell-ish positional split: quoted groups stay intact. */
export function splitArgs(input: string): string[] {
  const args: string[] = [];
  let cur = "";
  let quote: '"' | "'" | null = null;
  let started = false;
  for (let i = 0; i < input.length; i++) {
    const c = input[i];
    if (c === undefined) break;
    if (quote !== null) {
      if (c === quote) quote = null;
      else cur += c;
      continue;
    }
    if (c === '"' || c === "'") {
      quote = c;
      started = true;
      continue;
    }
    if (c === " " || c === "\t" || c === "\n") {
      if (started || cur.length > 0) {
        args.push(cur);
        cur = "";
        started = false;
      }
      continue;
    }
    cur += c;
  }
  if (started || cur.length > 0) args.push(cur);
  return args;
}

export interface ExpansionResult {
  ok: boolean;
  /** expanded prompt text when ok */
  text?: string;
  /** visible error (missing @file etc.) — the caller must NOT start a turn */
  error?: string;
}

/**
 * Expands one custom command for a submission:
 *   `$ARGUMENTS` (whole raw args), `$1`..`$9` (positionals), then `@path`
 *   inline file references (each ≤50kB with a boundary notice).
 */
export function expandCustomCommand(
  cmd: CustomCommand,
  rawArgs: string,
  workspaceRoot: string,
): ExpansionResult {
  const positionals = splitArgs(rawArgs);
  let text = cmd.body;
  text = text.split("$ARGUMENTS").join(rawArgs.trim());
  for (let n = 1; n <= 9; n++) {
    text = text.split("$" + n).join(positionals[n - 1] ?? "");
  }
  // @file inline expansion (path chars only; emails/urls untouched)
  const re = /(^|[\s(])@([A-Za-z0-9_./\\-]+)/g;
  let out = "";
  let last = 0;
  let m: RegExpExecArray | null;
  while ((m = re.exec(text)) !== null) {
    const matchEnd = m.index + m[0].length;
    const target = m[2] ?? "";
    const abs = path.isAbsolute(target) ? target : path.resolve(workspaceRoot, target);
    if (!fs.existsSync(abs) || !fs.statSync(abs).isFile()) {
      return { ok: false, error: "@" + target + " not found (resolved to " + abs + "); nothing was submitted." };
    }
    let content: string;
    try {
      content = fs.readFileSync(abs, "utf-8");
    } catch (e) {
      return { ok: false, error: "@" + target + " could not be read (" + (e as Error).message + "); nothing was submitted." };
    }
    const boundary = content.length > MAX_FILE_CHARS;
    if (boundary) content = content.slice(0, MAX_FILE_CHARS);
    const notice = boundary ? "\n[file truncated at 50kB boundary]" : "";
    const replacement =
      (m[1] ?? "") +
      "<file path=\"" + target + "\">\n" + content + notice + "\n</file>";
    out += text.slice(last, m.index) + replacement;
    last = matchEnd;
  }
  out += text.slice(last);
  return { ok: true, text: out.trim() };
}
