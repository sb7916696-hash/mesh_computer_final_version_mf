/**
 * The one global folder, `~/.harness`: settings, skills, agents, commands, plugins, MCP
 * servers, per-project memory, and the data folder with sessions and checkpoints. It
 * applies in every folder; a project's `.harness/` only adds to it, once trusted.
 *
 * Moving here from an older install only ever copies, so the originals stay in place.
 */
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { WorkspaceTrustStore } from "./permissions/workspace-trust.js";

export interface GlobalHomePaths {
  home: string;
  settings: string;
  skills: string;
  agents: string;
  commands: string;
  plugins: string;
  outputStyles: string;
  projects: string;
  data: string;
}

export function globalHomePaths(home = os.homedir()): GlobalHomePaths {
  const root = path.join(home, ".harness");
  return {
    home: root,
    settings: path.join(root, "settings.json"),
    skills: path.join(root, "skills"),
    agents: path.join(root, "agents"),
    commands: path.join(root, "commands"),
    plugins: path.join(root, "plugins"),
    outputStyles: path.join(root, "output-styles"),
    projects: path.join(root, "projects"),
    data: process.env.HARNESS_DATA_DIR ?? path.join(root, "data"),
  };
}

/** Where sessions, checkpoints and the key index live. */
export function defaultDataDir(home = os.homedir()): string {
  return globalHomePaths(home).data;
}

function readDoc(file: string): Record<string, unknown> {
  try {
    const doc: unknown = JSON.parse(fs.readFileSync(file, "utf-8"));
    return typeof doc === "object" && doc !== null && !Array.isArray(doc) ? (doc as Record<string, unknown>) : {};
  } catch {
    return {};
  }
}

function writeDoc(file: string, doc: Record<string, unknown>): void {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, JSON.stringify(doc, null, 2) + "\n", "utf-8");
}

const statePath = (paths: GlobalHomePaths): string => path.join(paths.home, "state.json");

function asRecord(value: unknown): Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value) ? (value as Record<string, unknown>) : {};
}

/** Older installs kept their data here. */
function legacyDataDir(): string {
  return path.join(process.env.APPDATA ?? path.join(os.homedir(), ".config"), "HarnessStudio");
}

function isInside(parent: string, child: string): boolean {
  const relative = path.relative(parent, child);
  return relative.length > 0 && !relative.startsWith("..") && !path.isAbsolute(relative);
}

function copyOldData(home: string, paths: GlobalHomePaths): boolean {
  if (process.env.HARNESS_DATA_DIR !== undefined || fs.existsSync(path.join(paths.data, "harness.db"))) return false;
  const legacy = legacyDataDir();
  // A folder outside this home belongs to some other profile, or to a test running in a throwaway one.
  if (!isInside(home, legacy) || !fs.existsSync(path.join(legacy, "harness.db"))) return false;
  fs.cpSync(legacy, paths.data, { recursive: true, force: false, errorOnExist: false });
  return true;
}

/**
 * Providers and MCP servers from THE-VEL's own project settings become global, because
 * otherwise they vanish as soon as another folder is opened. MCP servers run commands, so
 * this happens only if the user already trusted that folder. What the user set wins.
 */
function copyInstallSettings(home: string, paths: GlobalHomePaths, installRoot: string): string[] {
  const state = readDoc(statePath(paths));
  if (state.installSettingsCopied === true) return [];
  if (!new WorkspaceTrustStore(home).isAllowed(installRoot)) return [];
  const from = readDoc(path.join(installRoot, ".harness", "settings.json"));
  const user = readDoc(paths.settings);
  const added: string[] = [];
  for (const key of ["customProviders", "mcpServers"]) {
    const merged = asRecord(user[key]);
    for (const [name, value] of Object.entries(asRecord(from[key]))) {
      if (name in merged) continue;
      merged[name] = value;
      added.push(name);
    }
    if (Object.keys(merged).length > 0) user[key] = merged;
  }
  if (added.length > 0) writeDoc(paths.settings, user);
  writeDoc(statePath(paths), { ...readDoc(statePath(paths)), installSettingsCopied: true });
  return added;
}

export interface GlobalHomeReport {
  paths: GlobalHomePaths;
  copiedData: boolean;
  copiedSettings: string[];
}

/** Creates the global folder if needed. Safe to run on every start. */
export function ensureGlobalHome(opts: { home?: string; installRoot?: string } = {}): GlobalHomeReport {
  const home = opts.home ?? os.homedir();
  const paths = globalHomePaths(home);
  for (const dir of [paths.skills, paths.agents, paths.commands, paths.plugins, paths.outputStyles, paths.projects, paths.data]) {
    fs.mkdirSync(dir, { recursive: true });
  }
  if (!fs.existsSync(paths.settings)) writeDoc(paths.settings, {});
  const copiedData = copyOldData(home, paths);
  const copiedSettings = opts.installRoot !== undefined ? copyInstallSettings(home, paths, opts.installRoot) : [];
  return { paths, copiedData, copiedSettings };
}

/**
 * Copies skills kept in THE-VEL's own folder to the global one. It can be a lot of files,
 * so it runs in the background; existing skills are never overwritten.
 */
export async function copyInstallSkills(opts: { home?: string; installRoot: string }): Promise<boolean> {
  const home = opts.home ?? os.homedir();
  const paths = globalHomePaths(home);
  if (readDoc(statePath(paths)).installSkillsCopied === true) return false;
  if (!new WorkspaceTrustStore(home).isAllowed(opts.installRoot)) return false;
  const from = path.join(opts.installRoot, ".harness", "skills");
  if (fs.existsSync(from)) {
    await fs.promises.cp(from, paths.skills, { recursive: true, force: false, errorOnExist: false });
  }
  writeDoc(statePath(paths), { ...readDoc(statePath(paths)), installSkillsCopied: true });
  return fs.existsSync(from);
}
