/**
 * Read tool (master §7.2): cat -n numbered output, 1-indexed offset/limit,
 * >2000-line guard, binary rejection, image files return base64 blocks,
 * and mtimeMs recorded for Write/Edit freshness checks (spec 1).
 */
import { promises as fsp } from "node:fs";
import path from "node:path";
import { z } from "zod";
import { defineTool, errorOut, textOut } from "./registry.js";
import type { ToolContext, ToolOut } from "./registry.js";
import { normalizeKey, safeResolveInside } from "./paths.js";

const params = z.object({
  /** Absolute or workspace-relative path. */
  file_path: z.string().min(1),
  /** 1-based line number to start from. */
  offset: z.number().int().positive().optional(),
  /** Max lines to read (default 2000). */
  limit: z.number().int().positive().max(5000).optional(),
});

const DEFAULT_LIMIT = 2000;
const OUTPUT_MAX_LINES = 2000;
/** Hard memory cap: a Read never loads more than this many bytes (spec 15 §S11). */
const MAX_TEXT_BYTES = 8 * 1024 * 1024;
/** Image blocks are base64-inlined, so they get a tighter cap. */
const MAX_IMAGE_BYTES = 5 * 1024 * 1024;
const READ_CHUNK = 64 * 1024;

/**
 * Reads at most `maxBytes` from the start of a file. Bounding the read (rather
 * than `readFile`) is what keeps a multi-GB log from OOMing the server.
 */
async function readCapped(abs: string, maxBytes: number): Promise<{ buf: Buffer; bytes: number; capped: boolean }> {
  const fh = await fsp.open(abs, "r");
  try {
    const chunks: Buffer[] = [];
    let total = 0;
    let capped = false;
    const scratch = Buffer.alloc(READ_CHUNK);
    for (;;) {
      const { bytesRead } = await fh.read(scratch, 0, READ_CHUNK, total);
      if (bytesRead === 0) break;
      const room = maxBytes - total;
      if (bytesRead > room) {
        chunks.push(Buffer.from(scratch.subarray(0, room)));
        total = maxBytes;
        capped = true;
        break;
      }
      chunks.push(Buffer.from(scratch.subarray(0, bytesRead)));
      total += bytesRead;
    }
    return { buf: Buffer.concat(chunks, total), bytes: total, capped };
  } finally {
    await fh.close();
  }
}

const IMAGE_EXT = new Map<string, "image/png" | "image/jpeg" | "image/webp">([
  [".png", "image/png"],
  [".jpg", "image/jpeg"],
  [".jpeg", "image/jpeg"],
  [".webp", "image/webp"],
]);

function gutter(n: number): string {
  return String(n).padStart(6, " ");
}

async function recordRead(ctx: ToolContext, abs: string, stat: { mtimeMs: number }): Promise<void> {
  ctx.readFiles.set(normalizeKey(abs), { mtimeMs: stat.mtimeMs });
}

export const readTool = defineTool({
  name: "Read",
  description:
    "Read a file from the local filesystem. Returns cat -n numbered lines. Read images (png/jpg/webp) " +
    "as base64 image blocks. Text lines beyond the limit are omitted; request an offset/limit window to continue.",
  isReadOnly: true,
  parameters: params,
  async execute(args, ctx): Promise<ToolOut> {
    const a = params.parse(args) as { file_path: string; offset?: number; limit?: number };
    let abs: string;
    try {
      abs = safeResolveInside(ctx.workspaceRoot, a.file_path);
    } catch (e) {
      return errorOut((e as Error).message);
    }
    let stat;
    try {
      stat = await fsp.stat(abs);
    } catch {
      return errorOut("File not found: " + a.file_path);
    }
    if (stat.isDirectory()) {
      return errorOut("EISDIR: path is a directory; use Glob to search and Read on files: " + a.file_path);
    }

    const ext = path.extname(abs).toLowerCase();
    const mediaType = IMAGE_EXT.get(ext);
    if (mediaType) {
      if (stat.size > MAX_IMAGE_BYTES) {
        return errorOut(
          "Image is " + stat.size + " bytes, over the " + MAX_IMAGE_BYTES + "-byte Read cap: " + a.file_path +
            "\nDownscale it (or inspect it with Bash) instead of inlining it.",
        );
      }
      const buf = await fsp.readFile(abs);
      await recordRead(ctx, abs, stat);
      return {
        text: "Image file: " + path.basename(abs) + " (" + buf.length + " bytes; attached as image block)",
        isError: false,
        image: { mediaType, data64: buf.toString("base64") },
      };
    }

    let read: { buf: Buffer; bytes: number; capped: boolean };
    try {
      read = await readCapped(abs, MAX_TEXT_BYTES);
    } catch (e) {
      return errorOut("Read failed: " + (e as Error).message);
    }
    const buf = read.buf;

    for (let i = 0; i < Math.min(buf.length, 8192); i++) {
      if (buf[i] === 0) {
        return errorOut(
          "This file appears to be binary (" + stat.size + " bytes): " + a.file_path +
            "\nUse Bash (e.g. strings or xxd) instead of Read for binary files.",
        );
      }
    }

    const text = buf.toString("utf-8");
    const all = text.split("\n");
    const hasTrailingNewline = text.endsWith("\n");
    const lines = hasTrailingNewline ? all.slice(0, -1) : all;

    const offset = a.offset ?? 1;
    if (lines.length === 0) {
      await recordRead(ctx, abs, stat);
      return textOut("(empty file)");
    }
    if (offset > lines.length) {
      if (read.capped) {
        return errorOut(
          "Offset " + offset + " is past the " + MAX_TEXT_BYTES + "-byte Read cap (" + lines.length +
            " lines available): " + a.file_path + "\nUse Bash (sed/awk) to inspect later regions.",
        );
      }
      return errorOut(
        "Offset " + offset + " is beyond the end of file (" + lines.length + " lines total): " + a.file_path,
      );
    }
    if (!a.limit && lines.length > OUTPUT_MAX_LINES) {
      return errorOut(
        "File has " + (read.capped ? "more than " : "") + lines.length + " lines; refusing an implicit full Read over " +
          OUTPUT_MAX_LINES + " lines. Pass limit (e.g. limit=100) or use offset/limit windows.",
      );
    }
    const limit = a.limit ?? DEFAULT_LIMIT;
    const start = offset - 1;
    const window = lines.slice(start, start + limit);
    const body = window.map((line, i) => gutter(offset + i) + "\t" + line);
    await recordRead(ctx, abs, stat);

    let note = "";
    const remaining = lines.length - (start + window.length);
    if (read.capped) {
      note =
        "\n\n[read stopped at the " + MAX_TEXT_BYTES + "-byte cap; use Bash (sed/awk) for later regions]";
    } else if (remaining > 0 && !a.limit) {
      note = "\n\n(File has " + String(remaining) + " more lines past this read; continue with offset=" + (offset + window.length) + ")";
    }
    if (window.length === 0) {
      return textOut("(no lines in this window: offset=" + String(offset) + ")");
    }
    return textOut(body.join("\n") + note);
  },
});
