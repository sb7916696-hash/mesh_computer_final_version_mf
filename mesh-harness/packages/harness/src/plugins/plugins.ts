/**
 * Plugins: a directory bundling skills, slash commands, agents, hooks and MCP
 * servers, installed under `~/.harness/plugins/<name>`. The on-disk layout is
 * the one documented for Claude Code plugins (`.claude-plugin/plugin.json` plus
 * `skills/`, `commands/`, `agents/`, `hooks/hooks.json`, `.mcp.json`), so
 * existing plugins install as they are.
 *
 * Installing is the trust decision: an enabled plugin's hooks and MCP servers
 * run commands, so nothing here installs or enables a plugin on its own.
 */
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { McpServerConfigSchema, normalizeExternalMcpServer, type McpServerConfig } from "../mcp/config.js";
import { normalizeHookSettings, type HookConfig } from "../hooks/events.js";
import { parseLspServerMap, type LspServerSpec } from "../lsp/servers.js";
import type { CommandRootSpec } from "../commands/custom.js";
import type { SkillRootSpec } from "../skills/skills.js";

const MANIFEST_DIRS = [".claude-plugin", ".vel-plugin"];
const NAME = /^[a-z0-9][a-z0-9._-]*$/i;
const COPY_SKIP = new Set([".git", "node_modules"]);

export interface PluginInfo {
  name: string;
  version: string | null;
  description: string;
  root: string;
  enabled: boolean;
  skills: number;
  commands: number;
  agents: number;
  hooks: number;
  mcpServers: string[];
  warnings: string[];
  options: PluginOption[];
}

interface Manifest {
  userConfig?: unknown;
  name?: unknown;
  version?: unknown;
  description?: unknown;
  skills?: unknown;
  commands?: unknown;
  agents?: unknown;
  hooks?: unknown;
  mcpServers?: unknown;
  lspServers?: unknown;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function readJson(file: string): unknown {
  try {
    return JSON.parse(fs.readFileSync(file, "utf-8"));
  } catch {
    return undefined;
  }
}

export function pluginsDir(home = os.homedir()): string {
  return path.join(home, ".harness", "plugins");
}

function statePath(home: string): string {
  return path.join(pluginsDir(home), "state.json");
}

function disabledSet(home: string): Set<string> {
  const doc = readJson(statePath(home));
  const list = isRecord(doc) && Array.isArray(doc.disabled) ? doc.disabled : [];
  return new Set(list.filter((v): v is string => typeof v === "string"));
}

function readManifest(root: string): Manifest | null {
  for (const dir of MANIFEST_DIRS) {
    const doc = readJson(path.join(root, dir, "plugin.json"));
    if (isRecord(doc)) return doc;
  }
  return null;
}

/** Manifest paths are relative to the plugin; anything escaping it is ignored. */
function insideRoot(root: string, rel: string): string | null {
  const abs = path.resolve(root, rel);
  const within = path.relative(root, abs);
  return within.startsWith("..") || path.isAbsolute(within) ? null : abs;
}

function componentDirs(root: string, declared: unknown, fallback: string): string[] {
  const rels = typeof declared === "string"
    ? [declared]
    : Array.isArray(declared)
      ? declared.filter((v): v is string => typeof v === "string")
      : [];
  const dirs = [fallback, ...rels].map((rel) => insideRoot(root, rel)).filter((d): d is string => d !== null);
  return [...new Set(dirs)].filter((d) => fs.existsSync(d));
}

function countFiles(dir: string, match: (name: string) => boolean, depth = 0): number {
  if (depth > 6) return 0;
  let entries: fs.Dirent[];
  try {
    entries = fs.readdirSync(dir, { withFileTypes: true });
  } catch {
    return 0;
  }
  let total = 0;
  for (const e of entries) {
    if (e.name.startsWith(".") || COPY_SKIP.has(e.name)) continue;
    if (e.isDirectory()) total += countFiles(path.join(dir, e.name), match, depth + 1);
    else if (match(e.name)) total += 1;
  }
  return total;
}

function pluginHooks(root: string, manifest: Manifest): { hooks: HookConfig[]; skipped: string[] } {
  const hooks: HookConfig[] = [];
  const skipped: string[] = [];
  const sources: unknown[] = [];
  const conventional = readJson(path.join(root, "hooks", "hooks.json"));
  if (conventional !== undefined) sources.push(conventional);
  if (isRecord(manifest.hooks)) sources.push(manifest.hooks);
  if (typeof manifest.hooks === "string") {
    const file = insideRoot(root, manifest.hooks);
    const doc = file !== null ? readJson(file) : undefined;
    if (doc !== undefined) sources.push(doc);
  }
  for (const source of sources) {
    // hooks.json wraps the map as { hooks: {...} }; inline manifests use the map itself
    const body = isRecord(source) && isRecord(source.hooks) ? source.hooks : source;
    const normalized = normalizeHookSettings(body, root);
    hooks.push(...normalized.hooks);
    skipped.push(...normalized.skipped);
  }
  return { hooks, skipped };
}

/** `${CLAUDE_PLUGIN_ROOT}`, `${VAR}` and `${VAR:-default}`, expanded in memory only. */
function expandPluginValue(value: string, root: string): string {
  return value.replace(/\$\{([A-Za-z_][A-Za-z0-9_]*)(?::-([^}]*))?\}/g, (whole, name: string, fallback?: string) => {
    if (name === "CLAUDE_PLUGIN_ROOT") return root;
    return process.env[name] ?? fallback ?? whole;
  });
}

function expandDeep(value: unknown, root: string): unknown {
  if (typeof value === "string") return expandPluginValue(value, root);
  if (Array.isArray(value)) return value.map((v) => expandDeep(v, root));
  if (isRecord(value)) return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, expandDeep(v, root)]));
  return value;
}

function pluginMcp(root: string, manifest: Manifest): { servers: Record<string, McpServerConfig>; skipped: string[] } {
  const servers: Record<string, McpServerConfig> = {};
  const skipped: string[] = [];
  const declared =
    typeof manifest.mcpServers === "string"
      ? (() => {
          const file = insideRoot(root, manifest.mcpServers);
          return file !== null ? readJson(file) : undefined;
        })()
      : manifest.mcpServers;
  const doc = declared ?? readJson(path.join(root, ".mcp.json"));
  if (!isRecord(doc)) return { servers, skipped };
  const map = isRecord(doc.mcpServers) ? doc.mcpServers : doc;
  for (const [name, raw] of Object.entries(map)) {
    const normalized = normalizeExternalMcpServer(raw);
    const parsed = normalized !== null ? McpServerConfigSchema.safeParse(expandDeep(normalized, root)) : null;
    if (parsed?.success === true) servers[name] = parsed.data;
    else skipped.push("MCP server \"" + name + "\" uses an unsupported configuration");
  }
  return { servers, skipped };
}

/** A setting a plugin asks its user for, declared under `userConfig` in its manifest. */
export interface PluginOption {
  key: string;
  title: string;
  description: string;
  sensitive: boolean;
  required: boolean;
  /** Whether a value is saved. Sensitive values themselves live in the vault. */
  set: boolean;
}

function optionsPath(home: string): string {
  return path.join(pluginsDir(home), "options.json");
}

function savedOptions(home: string, plugin: string): Record<string, string> {
  const doc = readJson(optionsPath(home));
  const values = isRecord(doc) ? doc[plugin] : undefined;
  return isRecord(values) ? Object.fromEntries(Object.entries(values).filter((e): e is [string, string] => typeof e[1] === "string")) : {};
}

function pluginOptions(home: string, plugin: string, manifest: Manifest): PluginOption[] {
  if (!isRecord(manifest.userConfig)) return [];
  const saved = savedOptions(home, plugin);
  return Object.entries(manifest.userConfig).filter(([key]) => /^[A-Za-z_][A-Za-z0-9_]*$/.test(key)).map(([key, raw]) => {
    const spec = isRecord(raw) ? raw : {};
    return {
      key,
      title: typeof spec.title === "string" ? spec.title : key,
      description: typeof spec.description === "string" ? spec.description : "",
      sensitive: spec.sensitive === true,
      required: spec.required === true,
      set: key in saved,
    };
  });
}

/** Where a plugin's sensitive option is kept in the vault. */
export function pluginSecretId(plugin: string, key: string): string {
  return ("plugin-" + plugin + "-" + key).replace(/[^A-Za-z0-9_-]/g, "_");
}

/**
 * Saves a plugin's options. Sensitive values go to `storeSecret`; settings only ever
 * record that they were set.
 */
export async function setPluginOptions(
  home: string,
  plugin: string,
  values: Record<string, string>,
  storeSecret: (keyId: string, value: string) => Promise<void>,
): Promise<void> {
  const info = listPlugins(home).find((p) => p.name === plugin);
  if (info === undefined) throw new Error("Unknown plugin: " + plugin);
  const doc = readJson(optionsPath(home));
  const all = isRecord(doc) ? doc : {};
  const saved = savedOptions(home, plugin);
  for (const option of info.options) {
    const value = values[option.key];
    if (value === undefined || value === "") continue;
    if (option.sensitive) {
      await storeSecret(pluginSecretId(plugin, option.key), value);
      saved[option.key] = "";
    } else {
      saved[option.key] = value;
    }
  }
  fs.writeFileSync(optionsPath(home), JSON.stringify({ ...all, [plugin]: saved }, null, 2) + "\n", "utf-8");
}

/** Fills `${user_config.KEY}`. A sensitive one becomes a vault reference, resolved when connecting. */
function fillOptions<T>(value: T, home: string, plugin: string, manifest: Manifest): T {
  const options = pluginOptions(home, plugin, manifest);
  const saved = savedOptions(home, plugin);
  const fill = (v: unknown): unknown => {
    if (typeof v === "string") {
      return v.replace(/\$\{user_config\.([A-Za-z_][A-Za-z0-9_]*)\}/g, (whole, key: string) => {
        const option = options.find((o) => o.key === key);
        if (option === undefined || !option.set) return whole;
        return option.sensitive ? "${secret:" + pluginSecretId(plugin, key) + "}" : saved[key] ?? whole;
      });
    }
    if (Array.isArray(v)) return v.map(fill);
    if (isRecord(v)) return Object.fromEntries(Object.entries(v).map(([k, sub]) => [k, fill(sub)]));
    return v;
  };
  return fill(value) as T;
}

/** Problems a plugin author should fix, and notes that won't stop it working. */
export function validatePlugin(root: string): { errors: string[]; warnings: string[] } {
  const errors: string[] = [];
  const warnings: string[] = [];
  const resolved = path.resolve(root);
  const manifest = readManifest(resolved);
  if (manifest === null) return { errors: ["No readable .claude-plugin/plugin.json in " + resolved], warnings };
  if (typeof manifest.name !== "string") errors.push("plugin.json needs a \"name\"");
  else if (!NAME.test(manifest.name)) errors.push("\"" + manifest.name + "\" is not a valid plugin name");
  if (manifest.version === undefined) warnings.push("plugin.json has no \"version\"");
  else if (typeof manifest.version !== "string") errors.push("\"version\" must be text");
  if (typeof manifest.description !== "string") warnings.push("plugin.json has no \"description\"");
  for (const field of ["skills", "commands", "agents", "hooks", "mcpServers"] as const) {
    const declared = manifest[field];
    for (const rel of typeof declared === "string" ? [declared] : Array.isArray(declared) ? declared : []) {
      if (typeof rel !== "string") {
        errors.push("\"" + field + "\" must list paths");
        continue;
      }
      const abs = insideRoot(resolved, rel);
      if (abs === null) errors.push("\"" + field + "\" points outside the plugin: " + rel);
      else if (!fs.existsSync(abs)) errors.push("\"" + field + "\" points to a missing path: " + rel);
    }
  }
  const hooks = pluginHooks(resolved, manifest);
  const mcp = pluginMcp(resolved, manifest);
  warnings.push(...hooks.skipped, ...mcp.skipped);
  for (const dir of componentDirs(resolved, manifest.skills, "skills")) {
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      if (!entry.isDirectory()) continue;
      const file = path.join(dir, entry.name, "SKILL.md");
      if (!fs.existsSync(file)) {
        warnings.push("skills/" + entry.name + " has no SKILL.md");
        continue;
      }
      if (!/^---[\s\S]*?\bdescription:/.test(fs.readFileSync(file, "utf-8"))) errors.push("skills/" + entry.name + "/SKILL.md needs frontmatter with a description");
    }
  }
  return { errors, warnings };
}

function describePlugin(root: string, enabled: boolean, home: string): PluginInfo | null {
  const manifest = readManifest(root);
  if (manifest === null) return null;
  const name = typeof manifest.name === "string" ? manifest.name : path.basename(root);
  const hooks = pluginHooks(root, manifest);
  const mcp = pluginMcp(root, manifest);
  const sum = (dirs: string[], match: (n: string) => boolean): number =>
    dirs.reduce((total, dir) => total + countFiles(dir, match), 0);
  return {
    name,
    version: typeof manifest.version === "string" ? manifest.version : null,
    description: typeof manifest.description === "string" ? manifest.description : "",
    root,
    enabled,
    skills: sum(componentDirs(root, manifest.skills, "skills"), (n) => n === "SKILL.md"),
    commands: sum(componentDirs(root, manifest.commands, "commands"), (n) => n.toLowerCase().endsWith(".md")),
    agents: sum(componentDirs(root, manifest.agents, "agents"), (n) => n.toLowerCase().endsWith(".md")),
    hooks: hooks.hooks.length,
    mcpServers: Object.keys(mcp.servers),
    warnings: [...hooks.skipped, ...mcp.skipped],
    options: pluginOptions(home, name, manifest),
  };
}

export function listPlugins(home = os.homedir()): PluginInfo[] {
  const dir = pluginsDir(home);
  let entries: fs.Dirent[];
  try {
    entries = fs.readdirSync(dir, { withFileTypes: true });
  } catch {
    return [];
  }
  const disabled = disabledSet(home);
  const out: PluginInfo[] = [];
  for (const e of entries) {
    if (!e.isDirectory()) continue;
    const info = describePlugin(path.join(dir, e.name), !disabled.has(e.name), home);
    if (info !== null) out.push(info);
  }
  return out.sort((a, b) => a.name.localeCompare(b.name));
}

export interface PluginComponents {
  skillRoots: SkillRootSpec[];
  commandRoots: CommandRootSpec[];
  agentDirs: string[];
  hooks: HookConfig[];
  mcpServers: Record<string, McpServerConfig>;
  lspServers: LspServerSpec[];
}

function componentsFor(root: string, name: string, home: string, manifest: Manifest): PluginComponents {
  const out: PluginComponents = { skillRoots: [], commandRoots: [], agentDirs: [], hooks: [], mcpServers: {}, lspServers: [] };
  for (const dir of componentDirs(root, manifest.skills, "skills")) {
    out.skillRoots.push({ dir, source: "user", recursive: true, idPrefix: name });
  }
  for (const dir of componentDirs(root, manifest.commands, "commands")) {
    out.commandRoots.push({ dir, source: "user", idPrefix: name });
  }
  out.agentDirs.push(...componentDirs(root, manifest.agents, "agents"));
  // Hooks only see options that aren't sensitive, as environment variables.
  const saved = savedOptions(home, name);
  const env = Object.fromEntries(pluginOptions(home, name, manifest).filter((o) => o.set && !o.sensitive).map((o) => ["CLAUDE_PLUGIN_OPTION_" + o.key.toUpperCase(), saved[o.key] ?? ""]));
  out.hooks.push(...pluginHooks(root, manifest).hooks.map((h) => (Object.keys(env).length > 0 ? { ...h, env } : h)));
  for (const [server, config] of Object.entries(pluginMcp(root, manifest).servers)) {
    out.mcpServers[("plugin_" + name + "_" + server).replace(/[^A-Za-z0-9_-]/g, "_")] = fillOptions(config, home, name, manifest);
  }
  out.lspServers.push(...pluginLsp(root, manifest));
  return out;
}

/** A plugin's `.lsp.json` (or the manifest's inline `lspServers`). */
function pluginLsp(root: string, manifest: Manifest): LspServerSpec[] {
  const sources: Array<{ doc: unknown; where: string }> = [];
  if (typeof manifest.lspServers === "string") {
    const file = insideRoot(root, manifest.lspServers);
    if (file !== null) {
      const doc = readJson(file);
      if (doc !== undefined) sources.push({ doc, where: file });
    }
  } else if (isRecord(manifest.lspServers)) {
    sources.push({ doc: manifest.lspServers, where: path.join(root, "plugin.json lspServers") });
  }
  const conventional = path.join(root, ".lsp.json");
  if (sources.length === 0) {
    const doc = readJson(conventional);
    if (doc !== undefined) sources.push({ doc, where: conventional });
  }
  return sources.flatMap(({ doc, where }) => parseLspServerMap(doc, "plugin", where).servers);
}

/** Everything the enabled plugins contribute to a session. */
export function enabledPluginComponents(home = os.homedir()): PluginComponents {
  const out: PluginComponents = { skillRoots: [], commandRoots: [], agentDirs: [], hooks: [], mcpServers: {}, lspServers: [] };
  for (const plugin of listPlugins(home)) {
    if (!plugin.enabled) continue;
    const manifest = readManifest(plugin.root);
    if (manifest === null) continue;
    const components = componentsFor(plugin.root, plugin.name, home, manifest);
    out.skillRoots.push(...components.skillRoots);
    out.commandRoots.push(...components.commandRoots);
    out.agentDirs.push(...components.agentDirs);
    out.hooks.push(...components.hooks);
    Object.assign(out.mcpServers, components.mcpServers);
    out.lspServers.push(...components.lspServers);
  }
  return out;
}

/**
 * Components of a plugin directory that is not installed: what `--plugin-dir`
 * adds for one run (plugin evals use it to test a plugin before installing).
 */
export function pluginComponentsAt(root: string, home = os.homedir()): PluginComponents {
  const resolved = path.resolve(root);
  const manifest = readManifest(resolved);
  if (manifest === null) throw new Error("No .claude-plugin/plugin.json in " + resolved);
  const name = typeof manifest.name === "string" && NAME.test(manifest.name) ? manifest.name : path.basename(resolved);
  return componentsFor(resolved, name, home, manifest);
}

export function setPluginEnabled(home: string, name: string, enabled: boolean): void {
  const disabled = disabledSet(home);
  if (enabled) disabled.delete(name);
  else disabled.add(name);
  fs.mkdirSync(pluginsDir(home), { recursive: true });
  fs.writeFileSync(statePath(home), JSON.stringify({ disabled: [...disabled].sort() }, null, 2) + "\n", "utf-8");
}

/** Removes an installed plugin. `name` must be a direct child of the plugins dir. */
export function removePlugin(home: string, name: string): boolean {
  if (!NAME.test(name)) return false;
  const target = path.join(pluginsDir(home), name);
  if (!fs.existsSync(path.join(target))) return false;
  fs.rmSync(target, { recursive: true, force: true });
  setPluginEnabled(home, name, true);
  return true;
}

/** Copies a plugin directory in, replacing an earlier install of the same name. */
export function installPluginFromDir(home: string, source: string): PluginInfo {
  const src = path.resolve(source);
  const manifest = readManifest(src);
  if (manifest === null) {
    throw new Error("Not a plugin: " + src + " has no .claude-plugin/plugin.json");
  }
  const name = typeof manifest.name === "string" ? manifest.name : path.basename(src);
  if (!NAME.test(name)) throw new Error("Invalid plugin name: " + name);
  const target = path.join(pluginsDir(home), name);
  fs.mkdirSync(pluginsDir(home), { recursive: true });
  fs.rmSync(target, { recursive: true, force: true });
  fs.cpSync(src, target, {
    recursive: true,
    filter: (from) => !COPY_SKIP.has(path.basename(from)),
  });
  const info = describePlugin(target, !disabledSet(home).has(name), home);
  if (info === null) throw new Error("Plugin failed to load after install: " + name);
  return info;
}

function gitClone(url: string, target: string): void {
  const clone = spawnSync("git", ["clone", "--depth", "1", "--", url, target], {
    encoding: "utf-8",
    timeout: 180_000,
    windowsHide: true,
    env: { ...process.env, GIT_TERMINAL_PROMPT: "0" },
  });
  if (clone.status !== 0) {
    throw new Error("git clone failed: " + (clone.stderr || clone.error?.message || "unknown error").trim().slice(0, 300));
  }
}

/** Installs from a local folder, or from an https git URL (cloned, nothing executed). */
export function installPlugin(home: string, source: string): PluginInfo {
  const trimmed = source.trim();
  if (!/^https:\/\//i.test(trimmed)) return installPluginFromDir(home, trimmed);

  const temp = fs.mkdtempSync(path.join(os.tmpdir(), "vel-plugin-"));
  try {
    gitClone(trimmed, temp);
    return installPluginFromDir(home, temp);
  } finally {
    fs.rmSync(temp, { recursive: true, force: true });
  }
}

/* ---------------- marketplaces ---------------- */

export interface MarketplaceInfo {
  name: string;
  root: string;
  /** "claude" = already on disk from a Claude Code setup; read-only here */
  origin: "thevel" | "claude";
}

export interface MarketplacePlugin {
  /** `plugin@marketplace`, the id `installFromMarketplace` takes */
  id: string;
  name: string;
  marketplace: string;
  description: string;
  version: string | null;
}

function marketplacesDir(home: string): string {
  return path.join(home, ".harness", "marketplaces");
}

function readMarketplace(root: string): Record<string, unknown> | null {
  const doc = readJson(path.join(root, ".claude-plugin", "marketplace.json"));
  return isRecord(doc) && Array.isArray(doc.plugins) ? doc : null;
}

export function listMarketplaces(home = os.homedir()): MarketplaceInfo[] {
  const out: MarketplaceInfo[] = [];
  let entries: fs.Dirent[] = [];
  try {
    entries = fs.readdirSync(marketplacesDir(home), { withFileTypes: true });
  } catch {
    /* none added yet */
  }
  for (const e of entries) {
    const root = path.join(marketplacesDir(home), e.name);
    if (e.isDirectory() && readMarketplace(root) !== null) out.push({ name: e.name, root, origin: "thevel" });
  }
  const known = readJson(path.join(home, ".claude", "plugins", "known_marketplaces.json"));
  if (isRecord(known)) {
    for (const [name, value] of Object.entries(known)) {
      const root = isRecord(value) && typeof value.installLocation === "string" ? value.installLocation : null;
      if (root !== null && !out.some((m) => m.name === name) && readMarketplace(root) !== null) {
        out.push({ name, root, origin: "claude" });
      }
    }
  }
  return out.sort((a, b) => a.name.localeCompare(b.name));
}

/** Adds a catalog from a folder, an https git URL, or GitHub `owner/repo`. */
export function addMarketplace(home: string, source: string): MarketplaceInfo {
  const trimmed = source.trim();
  const url = /^[\w.-]+\/[\w.-]+$/.test(trimmed) && !fs.existsSync(trimmed) ? "https://github.com/" + trimmed + ".git" : trimmed;
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), "vel-market-"));
  try {
    const clone = path.join(temp, "repo");
    if (/^https:\/\//i.test(url)) gitClone(url, clone);
    else fs.cpSync(path.resolve(url), clone, { recursive: true, filter: (from) => !COPY_SKIP.has(path.basename(from)) });
    const doc = readMarketplace(clone);
    if (doc === null) throw new Error("Not a marketplace: no .claude-plugin/marketplace.json");
    const name = typeof doc.name === "string" ? doc.name : path.basename(trimmed, ".git");
    if (!NAME.test(name)) throw new Error("Invalid marketplace name: " + name);
    const target = path.join(marketplacesDir(home), name);
    fs.mkdirSync(marketplacesDir(home), { recursive: true });
    fs.rmSync(target, { recursive: true, force: true });
    fs.cpSync(clone, target, { recursive: true });
    return { name, root: target, origin: "thevel" };
  } finally {
    fs.rmSync(temp, { recursive: true, force: true });
  }
}

export function removeMarketplace(home: string, name: string): boolean {
  if (!NAME.test(name)) return false;
  const target = path.join(marketplacesDir(home), name);
  if (!fs.existsSync(target)) return false;
  fs.rmSync(target, { recursive: true, force: true });
  return true;
}

export function listMarketplacePlugins(home = os.homedir()): MarketplacePlugin[] {
  const out: MarketplacePlugin[] = [];
  for (const market of listMarketplaces(home)) {
    const plugins = readMarketplace(market.root)?.plugins;
    if (!Array.isArray(plugins)) continue;
    for (const entry of plugins) {
      if (!isRecord(entry) || typeof entry.name !== "string") continue;
      out.push({
        id: entry.name + "@" + market.name,
        name: entry.name,
        marketplace: market.name,
        description: typeof entry.description === "string" ? entry.description : "",
        version: typeof entry.version === "string" ? entry.version : null,
      });
    }
  }
  return out.sort((a, b) => a.name.localeCompare(b.name));
}

/** Installs `plugin@marketplace`, or `plugin` when only one marketplace has it. */
export function installFromMarketplace(home: string, id: string): PluginInfo {
  const [pluginName = "", marketName] = id.split("@");
  const matches = listMarketplaces(home)
    .filter((m) => marketName === undefined || m.name === marketName)
    .flatMap((market) => {
      const plugins = readMarketplace(market.root)?.plugins;
      const entry = Array.isArray(plugins)
        ? plugins.find((p) => isRecord(p) && p.name === pluginName)
        : undefined;
      return isRecord(entry) ? [{ market, entry }] : [];
    });
  const match = matches[0];
  if (match === undefined) throw new Error("No marketplace offers " + id);
  if (matches.length > 1) throw new Error("Several marketplaces offer " + pluginName + ". Use plugin@marketplace.");

  const { market, entry } = match;
  const source = entry.source;
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), "vel-plugin-"));
  try {
    let dir: string;
    if (typeof source === "string") {
      const inside = insideRoot(market.root, source);
      if (inside === null || !fs.existsSync(inside)) throw new Error("Plugin path not found in marketplace: " + source);
      dir = inside;
    } else if (isRecord(source)) {
      const url = source.source === "github" && typeof source.repo === "string"
        ? "https://github.com/" + source.repo + ".git"
        : typeof source.url === "string" ? source.url : null;
      if (url === null || !/^https:\/\//i.test(url)) throw new Error("Unsupported plugin source for " + pluginName);
      dir = path.join(temp, "repo");
      gitClone(url, dir);
    } else {
      throw new Error("Unsupported plugin source for " + pluginName);
    }
    // A marketplace entry may stand in for the plugin's own manifest.
    if (readManifest(dir) === null) {
      const copy = path.join(temp, "copy");
      fs.cpSync(dir, copy, { recursive: true, filter: (from) => !COPY_SKIP.has(path.basename(from)) });
      fs.mkdirSync(path.join(copy, ".claude-plugin"), { recursive: true });
      fs.writeFileSync(path.join(copy, ".claude-plugin", "plugin.json"), JSON.stringify({
        name: pluginName,
        ...(typeof entry.version === "string" ? { version: entry.version } : {}),
        ...(typeof entry.description === "string" ? { description: entry.description } : {}),
      }));
      dir = copy;
    }
    return installPluginFromDir(home, dir);
  } finally {
    fs.rmSync(temp, { recursive: true, force: true });
  }
}
