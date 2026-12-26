/**
 * Write tool: create/overwrite text files. An existing file MUST have been
 * Read this turn with matching mtime (spec 1 freshness rule).
 */
import { promises as fsp } from "node:fs";
import path from "node:path";
import { z } from "zod";
import { defineTool, errorOut, textOut } from "./registry.js";
import type { ToolOut } from "./registry.js";
import { normalizeKey, safeResolveInside } from "./paths.js";

const params = z.object({
  file_path: z.string().min(1),
  content: z.string().max(1_000_000),
});

const MTIME_TOLERANCE_MS = 20;

export const writeTool = defineTool({
  name: "Write",
  description:
    "Create or fully overwrite a file with text content. Existing files must have been Read first " +
    "(freshens recorded via the Read tool). Creates missing parent directories.",
  isReadOnly: false,
  parameters: params,
  async execute(args, ctx): Promise<ToolOut> {
    const a = params.parse(args) as { file_path: string; content: string };
    let abs: string;
    try {
      abs = safeResolveInside(ctx.workspaceRoot, a.file_path);
    } catch (e) {
      return errorOut((e as Error).message);
    }
    let existed = false;
    try {
      await fsp.access(abs);
      existed = true;
    } catch {
      existed = false;
    }
    if (existed) {
      const key = normalizeKey(abs);
      const readState = ctx.readFiles.get(key);
      if (!readState) {
        return errorOut(
          "REFUSING to overwrite unread file: " + a.file_path +
            ". Read it with the Read tool first (spec 1: Write requires prior Read for existing paths).",
        );
      }
      const stat = await fsp.stat(abs);
      if (Math.abs(stat.mtimeMs - (readState as { mtimeMs: number }).mtimeMs) > MTIME_TOLERANCE_MS) {
        ctx.readFiles.delete(key);
        return errorOut(
          "File has been externally modified since Read (mtime drift): " + a.file_path +
            ". Re-read it before writing.",
        );
      }
    }
    await fsp.mkdir(path.dirname(abs), { recursive: true });
    await fsp.writeFile(abs, a.content, "utf-8");
    const stat = await fsp.stat(abs);
    ctx.readFiles.set(normalizeKey(abs), { mtimeMs: stat.mtimeMs });
    return textOut("Wrote " + a.content.length + " chars to " + a.file_path);
  },
});
