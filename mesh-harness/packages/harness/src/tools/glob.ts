/**
 * Glob tool: fast-glob with node_modules/.git excluded, 500-entry cap,
 * newest-modified-first ordering.
 */
import fg from "fast-glob";
import path from "node:path";
import { promises as fsp } from "node:fs";
import { z } from "zod";
import { defineTool, errorOut, textOut } from "./registry.js";
import type { ToolOut } from "./registry.js";

const params = z.object({
  /** Fast-glob pattern, e.g. src double-star ts */
  pattern: z.string().min(1),
  /** Optional workspace-relative base directory. */
  path: z.string().optional(),
});

const CAP = 500;

export const globTool = defineTool({
  name: "Glob",
  description:
    "Find files and folders by glob pattern (relative to workspace root). Folders end with /. Newest first. " +
    "node_modules and .git are excluded.",
  isReadOnly: true,
  parameters: params,
  async execute(args, ctx): Promise<ToolOut> {
    const a = params.parse(args) as { pattern: string; path?: string };
    const base = a.path ? path.resolve(ctx.workspaceRoot, a.path) : ctx.workspaceRoot;
    if (!base.startsWith(path.resolve(ctx.workspaceRoot))) {
      return errorOut("Path escapes the workspace root: " + (a.path ?? ""));
    }
    // Folders that match are listed too, marked with a trailing "/". With files only, a folder
    // holding nothing but sub-folders came back "(No matching files)", and a model told to clear
    // the folder believed it was already empty and deleted nothing (2026-11-08).
    const files = await fg(a.pattern, {
      cwd: base,
      dot: true,
      absolute: false,
      onlyFiles: false,
      markDirectories: true,
      ignore: ["**/node_modules/**", "**/.git/**", "node_modules", ".git"],
    });
    if (files.length === 0) {
      return textOut("(Nothing matches the pattern: " + a.pattern + ")");
    }
    const withMtime = await Promise.all(
      files.slice(0, CAP).map(async (rel) => {
        const abs = path.resolve(base, rel);
        try {
          const st = await fsp.stat(abs);
          return { rel, mtimeMs: st.mtimeMs };
        } catch {
          return { rel, mtimeMs: 0 };
        }
      }),
    );
    withMtime.sort((x, y) => y.mtimeMs - x.mtimeMs);
    const truncated = files.length > CAP;
    const note = truncated ? "\n(" + files.length + " matches; showing newest " + CAP + ")" : "";
    return textOut(withMtime.map((f) => f.rel).join("\n") + note);
  },
});
