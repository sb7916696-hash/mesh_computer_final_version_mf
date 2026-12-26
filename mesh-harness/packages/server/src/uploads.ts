/**
 * File uploads from the user's computer (composer paperclip).
 *
 * Uploaded bytes are copied into the session's workspace at
 * `.harness/uploads/<sessionId>/`, so the ordinary Read/Bash tools can open
 * them with the same path guard as any other workspace file. Names are
 * sanitised to a single path segment, writes use an exclusive open, and every
 * resolved path is checked against the session folder before it is touched.
 */
import fs from "node:fs";
import { promises as fsp } from "node:fs";
import path from "node:path";

/** 25 MiB per file. Fastify's route-level body limit mirrors this number. */
export const MAX_UPLOAD_BYTES = 25 * 1024 * 1024;
/** A session may hold this many uploaded files before the oldest cleanup. */
export const MAX_UPLOAD_FILES = 200;

const IMAGE_EXTENSIONS = new Set([
  ".png",
  ".jpg",
  ".jpeg",
  ".gif",
  ".webp",
  ".bmp",
  ".avif",
  ".ico",
  ".tif",
  ".tiff",
]);

const WINDOWS_RESERVED = /^(con|prn|aux|nul|com[1-9]|lpt[1-9])(?:\.|$)/i;

export interface StoredUpload {
  name: string;
  path: string;
  size: number;
  type: "file" | "image";
}

export function uploadsRoot(workspaceRoot: string): string {
  return path.join(workspaceRoot, ".harness", "uploads");
}

export function sessionUploadDir(workspaceRoot: string, sessionId: string): string {
  return path.join(uploadsRoot(workspaceRoot), safeSegment(sessionId));
}

/**
 * One safe path segment: no directories, no traversal, no control characters,
 * no Windows-reserved device names, no trailing dots/spaces.
 */
export function sanitizeUploadName(raw: string): string {
  let name = path.basename(raw.replace(/\\/g, "/"));
  name = name.replace(/[\u0000-\u001f\u007f<>:"/\\|?*]/g, "_").trim();
  name = name.replace(/[. ]+$/g, "");
  if (name === "" || name === "." || name === "..") name = "file";
  if (WINDOWS_RESERVED.test(name)) name = "_" + name;
  if (name.length > 180) {
    const ext = path.extname(name).slice(0, 20);
    name = name.slice(0, 180 - ext.length) + ext;
  }
  return name;
}

function safeSegment(value: string): string {
  if (!/^[A-Za-z0-9._-]+$/.test(value) || value === "." || value === "..") {
    throw new Error("Invalid session id for uploads");
  }
  return value;
}

export function isImageUpload(name: string, hint?: "file" | "image"): boolean {
  if (hint === "image") return true;
  return IMAGE_EXTENSIONS.has(path.extname(name).toLowerCase());
}

/** True only when `candidate` resolves to a direct child of `dir`. */
function inside(dir: string, candidate: string): boolean {
  const base = path.resolve(dir);
  const target = path.resolve(candidate);
  return target.startsWith(base + path.sep);
}

async function nextFreePath(dir: string, name: string): Promise<string> {
  const ext = path.extname(name);
  const stem = ext.length > 0 ? name.slice(0, -ext.length) : name;
  for (let index = 0; index < 1000; index += 1) {
    const candidate = path.join(dir, index === 0 ? name : `${stem} (${index})${ext}`);
    try {
      await fsp.access(candidate);
    } catch {
      return candidate;
    }
  }
  throw new Error("Too many files with the same name in this session");
}

async function countFiles(dir: string): Promise<number> {
  try {
    const entries = await fsp.readdir(dir, { withFileTypes: true });
    return entries.filter((entry) => entry.isFile()).length;
  } catch {
    return 0;
  }
}

export async function storeUpload(input: {
  workspaceRoot: string;
  sessionId: string;
  name: string;
  data: Buffer;
  type?: "file" | "image";
}): Promise<StoredUpload> {
  const dir = sessionUploadDir(input.workspaceRoot, input.sessionId);
  await fsp.mkdir(dir, { recursive: true });

  const existing = await countFiles(dir);
  if (existing >= MAX_UPLOAD_FILES) {
    throw new Error(
      `This session already has ${MAX_UPLOAD_FILES} uploaded files; remove one before adding more`,
    );
  }

  const name = sanitizeUploadName(input.name);
  const target = await nextFreePath(dir, name);
  if (!inside(dir, target)) throw new Error("Upload resolved outside the session folder");

  await fsp.writeFile(target, input.data, { flag: "wx", mode: 0o600 });
  const storedName = path.basename(target);
  return {
    name: storedName,
    path: relativeUploadPath(input.workspaceRoot, target),
    size: input.data.length,
    type: isImageUpload(storedName, input.type) ? "image" : "file",
  };
}

export function relativeUploadPath(workspaceRoot: string, absolute: string): string {
  return path.relative(workspaceRoot, absolute).split(path.sep).join("/");
}

/** Deletes one uploaded file, refusing anything outside the session folder. */
export async function removeUpload(
  workspaceRoot: string,
  sessionId: string,
  name: string,
): Promise<boolean> {
  const dir = sessionUploadDir(workspaceRoot, sessionId);
  const target = path.join(dir, path.basename(name));
  if (!inside(dir, target)) return false;
  try {
    await fsp.unlink(target);
    return true;
  } catch {
    return false;
  }
}

/** Best-effort cleanup when a session is deleted. */
export function removeUploads(workspaceRoot: string, sessionId: string): void {
  try {
    const dir = sessionUploadDir(workspaceRoot, sessionId);
    if (fs.existsSync(dir)) fs.rmSync(dir, { recursive: true, force: true });
  } catch {
    /* cleanup is best-effort */
  }
}
