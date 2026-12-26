/**
 * Which folder to open next time. Without this every restart went back to wherever
 * `npm start` ran, so work carried on in the wrong folder without the user noticing.
 */
import fs from "node:fs";
import path from "node:path";

const MAX_RECENT = 8;

interface WorkspaceState {
  lastWorkspace?: string;
  recentWorkspaces?: string[];
}

function statePath(home: string): string {
  return path.join(home, ".harness", "state.json");
}

function read(home: string): WorkspaceState {
  try {
    const doc: unknown = JSON.parse(fs.readFileSync(statePath(home), "utf-8"));
    return typeof doc === "object" && doc !== null ? (doc as WorkspaceState) : {};
  } catch {
    return {};
  }
}

function isDirectory(dir: string): boolean {
  try {
    return fs.statSync(dir).isDirectory();
  } catch {
    return false;
  }
}

export function rememberWorkspace(home: string, dir: string): void {
  const state = read(home);
  const recent = [dir, ...(state.recentWorkspaces ?? []).filter((d) => d !== dir)].slice(0, MAX_RECENT);
  fs.mkdirSync(path.dirname(statePath(home)), { recursive: true });
  fs.writeFileSync(statePath(home), JSON.stringify({ ...state, lastWorkspace: dir, recentWorkspaces: recent }, null, 2) + "\n", "utf-8");
}

/** Folders opened before, newest first, leaving out any that have since gone. */
export function recentWorkspaces(home: string): string[] {
  return (read(home).recentWorkspaces ?? []).filter(isDirectory);
}

/**
 * The folder to open when none was named. Started from inside a project, that project.
 * Started from THE-VEL's own folder, the last one used, or else a projects folder: the
 * agent should not be set loose on THE-VEL's own source because of where it was launched.
 */
export function initialWorkspace(cwd: string, home: string): string {
  const isThisApp = fs.existsSync(path.join(cwd, "packages", "harness", "package.json"));
  if (!isThisApp) return cwd;
  const last = read(home).lastWorkspace;
  if (last !== undefined && isDirectory(last)) return last;
  const fallback = path.join(home, "THE-VEL Projects");
  fs.mkdirSync(fallback, { recursive: true });
  return fallback;
}

export interface BrowseResult {
  path: string;
  parent: string | null;
  dirs: string[];
}

/** The folders inside `dir`, for picking one without typing its path. */
export function browseDirectory(dir: string): BrowseResult {
  const resolved = path.resolve(dir);
  const dirs = fs.readdirSync(resolved, { withFileTypes: true })
    .filter((e) => e.isDirectory() && !e.name.startsWith(".") && !e.name.startsWith("$") && e.name !== "node_modules")
    .map((e) => e.name)
    .sort((a, b) => a.localeCompare(b));
  const parent = path.dirname(resolved);
  return { path: resolved, parent: parent === resolved ? null : parent, dirs };
}
