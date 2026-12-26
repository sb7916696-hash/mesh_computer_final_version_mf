/** Path helpers shared by the file tools (inside-workspace containment). */
import path from "node:path";
import { isWindows } from "../platform.js";

/** Resolves and ensures the path stays inside workspaceRoot. */
export function safeResolveInside(workspaceRoot: string, candidate: string, cwd = workspaceRoot): string {
  const abs = path.isAbsolute(candidate) ? candidate : path.resolve(cwd, candidate);
  const root = path.resolve(workspaceRoot);
  if (path.relative(root, abs).startsWith("..")) {
    throw new Error("Path escapes the workspace root: " + candidate);
  }
  return abs;
}

/** Normalizes a path for the readFiles map (so \"a\\b" and \"a/b" collide on match). */
export function normalizeKey(absPath: string): string {
  return isWindows() ? absPath.toLowerCase() : absPath;
}
