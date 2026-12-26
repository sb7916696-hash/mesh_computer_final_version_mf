/**
 * Edit tool: exact-string replace with an in-turn prior Read requirement,
 * CRLF/LF normalization, replace_all semantics, occurrence-count errors.
 */
import { promises as fsp } from "node:fs";
import { z } from "zod";
import { defineTool, errorOut, textOut } from "./registry.js";
import type { ToolOut } from "./registry.js";
import { normalizeKey, safeResolveInside } from "./paths.js";

const params = z.object({
  file_path: z.string().min(1),
  old_string: z.string().min(1),
  new_string: z.string(),
  replace_all: z.boolean().default(false),
});

const MTIME_TOLERANCE_MS = 20;

function countOccurrences(haystack: string, needle: string): number {
  if (needle.length === 0) return 0;
  let n = 0;
  let idx = haystack.indexOf(needle);
  while (idx !== -1) {
    n += 1;
    idx = haystack.indexOf(needle, idx + needle.length);
  }
  return n;
}

export const editTool = defineTool({
  name: "Edit",
  description:
    "Replace exact text inside a file (must Read it first this turn). Prefer unique context " +
    "around the edit; set replace_all=true only for a global replacement.",
  isReadOnly: false,
  parameters: params,
  async execute(args, ctx): Promise<ToolOut> {
    const a = params.parse(args) as {
      file_path: string;
      old_string: string;
      new_string: string;
      replace_all: boolean;
    };
    let abs: string;
    try {
      abs = safeResolveInside(ctx.workspaceRoot, a.file_path);
    } catch (e) {
      return errorOut((e as Error).message);
    }

    const key = normalizeKey(abs);
    const readState = ctx.readFiles.get(key);
    if (!readState) {
      return errorOut(
        "Cannot edit " + a.file_path + ": it has not been Read this turn. Use the Read tool first.",
      );
    }
    const stat = await fsp.stat(abs);
    if (Math.abs(stat.mtimeMs - readState.mtimeMs) > MTIME_TOLERANCE_MS) {
      ctx.readFiles.delete(key);
      return errorOut(
        "File has been modified since Read (mtime drift): " + a.file_path + ". Re-Read before editing.",
      );
    }

    const buf = await fsp.readFile(abs);
    let raw = buf.toString("utf-8");
    const hadCRLF = raw.includes("\r\n");
    const content = hadCRLF ? raw.replace(/\r\n/g, "\n") : raw;

    if (a.old_string === a.new_string) {
      return errorOut("old_string and new_string are identical; nothing to edit.");
    }

    const oldNorm = a.old_string.replace(/\r\n/g, "\n");
    const newNorm = a.new_string.replace(/\r\n/g, "\n");
    const occurrences = countOccurrences(content, oldNorm);
    if (occurrences === 0) {
      return errorOut(
        "No occurrence of old_string in " + a.file_path +
          ". Re-Read the file to see exact current content, mind whitespace, and retry.",
      );
    }
    if (occurrences > 1 && !a.replace_all) {
      return errorOut(
        "old_string matches " + occurrences + " occurrences in " + a.file_path +
          ". Add more surrounding lines for uniqueness, or pass replace_all: true.",
      );
    }

    const replaced = a.replace_all
      ? content.split(oldNorm).join(newNorm)
      : content.replace(oldNorm, newNorm);
    if (replaced === content) {
      return errorOut("Edit produced identical content; discarded.");
    }
    raw = hadCRLF ? replaced.replace(/\n/g, "\r\n") : replaced;
    await fsp.writeFile(abs, raw, "utf-8");
    const after = await fsp.stat(abs);
    ctx.readFiles.set(key, { mtimeMs: after.mtimeMs });
    const howMany = a.replace_all ? occurrences : 1;
    return textOut(
      "Replaced " + howMany + (howMany === 1 ? " occurrence" : " occurrences") + " in " + a.file_path,
    );
  },
});
