/**
 * Grep tool: wraps the vendored ripgrep binary (@vscode/ripgrep rgPath) with
 * --json parsing, files_with_matches/count/content output modes, -i/-A/-B/-C,
 * glob filters, --multiline and per-file --max-count head_limit.
 */
import { spawn } from "node:child_process";
import type { ChildProcessByStdio } from "node:child_process";
import type { Readable } from "node:stream";
import path from "node:path";
import { z } from "zod";
import { rgPath } from "@vscode/ripgrep";
import { defineTool, errorOut, textOut } from "./registry.js";
import type { ToolOut } from "./registry.js";
import { isWindows } from "../platform.js";
import { safeResolveInside } from "./paths.js";

const params = z.object({
  /** Rust regex pattern (ripgrep syntax). */
  pattern: z.string().min(1),
  /** Search root (workspace-relative). */
  path: z.string().optional(),
  /** Glob limitation(s), as a single string. */
  include: z.string().optional(),
  /** ripgrep --type filter (e.g. "ts"). */
  type: z.string().optional(),
  output_mode: z.enum(["content", "files_with_matches", "count"]).default("content"),
  case_insensitive: z.boolean().default(false),
  after_lines: z.number().int().min(0).max(50).default(0),
  before_lines: z.number().int().min(0).max(50).default(0),
  multiline: z.boolean().default(false),
  /** Per-file --max-count cap. */
  head_limit: z.number().int().min(1).max(10_000).optional(),
});

type GrepArgs = {
  pattern: string;
  path?: string;
  include?: string;
  type?: string;
  output_mode: "content" | "files_with_matches" | "count";
  case_insensitive: boolean;
  after_lines: number;
  before_lines: number;
  multiline: boolean;
  head_limit?: number;
};

interface RipJsonEvent {
  type: "begin" | "match" | "context" | "end" | "summary";
  data: {
    /** ripgrep --json puts the file path under `path.text`. */
    path?: { text: string };
    line_number?: number;
    lines?: { text: string };
  };
}

function collectArgs(a: GrepArgs, root: string): string[] {
  const args = ["--json"];
  if (a.case_insensitive) args.push("-i");
  if (a.multiline) args.push("--multiline");
  if (a.after_lines > 0) args.push("--after-context", String(a.after_lines));
  if (a.before_lines > 0) args.push("--before-context", String(a.before_lines));
  if (a.head_limit) args.push("--max-count", String(a.head_limit));
  if (a.include) args.push("--glob", a.include);
  if (a.type) args.push("--type", a.type);
  args.push("--", a.pattern);
  if (a.path) args.push(path.resolve(root, a.path));
  return args;
}

export const grepTool = defineTool({
  name: "Grep",
  description:
    "Search file content with ripgrep. Output modes: content (per-line matches with optional context), " +
    "files_with_matches, count. case_insensitive, multiline, per-file head_limit supported.",
  isReadOnly: true,
  parameters: params,
  async execute(args, ctx): Promise<ToolOut> {
    const a = params.parse(args) as GrepArgs;
    // Path jail (spec 1 / §14): a search root outside the workspace is refused
    // (traversal like `..`, absolute outside paths) — same contract as Glob.
    if (a.path !== undefined && a.path.length > 0) {
      try {
        safeResolveInside(ctx.workspaceRoot, a.path);
      } catch (e) {
        return errorOut((e as Error).message);
      }
    }
    const rgArgs = collectArgs(a, ctx.workspaceRoot);
    let rgProc: ChildProcessByStdio<null, Readable, Readable>;
    try {
      rgProc = spawn(rgPath, rgArgs, {
        cwd: path.resolve(ctx.workspaceRoot),
        windowsHide: isWindows(),
        stdio: ["ignore", "pipe", "pipe"], 
      });
    } catch (e) {
      return errorOut("Failed to spawn ripgrep: " + (e as Error).message);
    }

    let stdout = "";
    let stderr = "";
    rgProc.stdout.on("data", (chunk: Buffer) => {
      if (stdout.length < 2_000_000) stdout += chunk.toString("utf-8");
    });
    rgProc.stderr.on("data", (chunk: Buffer) => (stderr += chunk.toString("utf-8")));

    const abortFn = () => {
      try {
        rgProc.kill("SIGKILL");
      } catch { /* already dead */ }
    };
    if (ctx.signal.aborted) abortFn();
    else ctx.signal.addEventListener("abort", abortFn, { once: true });

    let exitCode = -1;
    let failed = false;
    try {
      exitCode = await new Promise<number>((resolve, _reject) => {
        rgProc.on("error", (err: NodeJS.ErrnoException) => {
          failed = true;
          stderr += "\n" + err.message;
          resolve(-1);
        });
        rgProc.on("close", (code: number | null | undefined) => resolve(code ?? -1));
      });
    } catch (e) {
      failed = true;
      stderr += (e as Error).message;
    }
    ctx.signal.removeEventListener("abort", abortFn);
    if (ctx.signal.aborted) {
      try { rgProc.kill("SIGKILL"); } catch { /* dying */ }
      return errorOut("Grep cancelled by abort signal.");
    }

    if (exitCode === 2 || (failed && stderr.trim().length > 0)) {
      return errorOut("ripgrep error: " + (stderr.trim() || "unknown failure") + " (exit " + String(exitCode) + ")");
    }

    const events: RipJsonEvent[] = [];
    for (const line of stdout.split("\n")) {
      const trimmed = line.trim();
      if (trimmed.length === 0) continue;
      try {
        events.push(JSON.parse(trimmed) as RipJsonEvent);
      } catch {
        /* non-JSON lines are discarded */
      }
    }

    if (a.output_mode === "content") {
      const lines: string[] = [];
      for (const evt of events) {
        if (evt.type !== "match" && evt.type !== "context") continue;
        const file = evt.data.path?.text ?? "";
        const lineText = (evt.data.lines?.text ?? "").replace(/\n$/, "");
        lines.push(
          file + ":" + String(evt.data.line_number ?? "?") + (evt.type === "match" ? ": " : "- ") + lineText,
        );
      }
      if (lines.length === 0) return textOut("(No matches)");
      return textOut(lines.join("\n"));
    }

    // per-file aggregation for files_with_matches / count
    const perFile = new Map<string, number>();
    for (const evt of events) {
      if (evt.type !== "match") continue;
      const file = evt.data.path?.text ?? "";
      perFile.set(file, (perFile.get(file) ?? 0) + 1);
    }
    if (a.output_mode === "files_with_matches") {
      if (perFile.size === 0) return textOut("(No matches)");
      return textOut([...perFile.keys()].join("\n"));
    }
    // count mode
    if (perFile.size === 0) return textOut("(No matches)");
    const lines: string[] = [];
    for (const [file, n] of perFile) lines.push(file + ": " + String(n));
    return textOut(lines.join("\n"));
  },
});
